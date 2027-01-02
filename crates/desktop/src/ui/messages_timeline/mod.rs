use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::{TableData, TextView as BaseTextView};
use gpui_kit::component::input::{InputState, Textarea, TextareaState};
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, Size, h_flex, v_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, Entity, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, ObjectFit, Overflow, ParentElement as _, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledImage as _,
    Window, div, img, linear_color_stop, linear_gradient, px,
};

use crate::domain::*;
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::config::DesktopConfig;
use crate::infra::markdown::{
    MarkdownOutlineNode, MarkdownSegment, split_markdown_outline, split_markdown_preserving_tables,
};
use crate::infra::service::AgentBackend;
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{AppState, ResourcesTab, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
pub use crate::ui::code_view::{
    CodeLineHighlight, render_selectable_code_body, render_selectable_code_body_with_highlight,
    render_treesitter_code_card,
};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, floating_bubble_border, floating_bubble_shadow,
    inline_label, status_label,
};
use crate::ui::motion;
use crate::ui::summary_panel::{
    HeadingBoundsMap, HeadingBoundsStore, SUMMARY_GUTTER_COMPACT_PX, SUMMARY_GUTTER_EXPANDED_PX,
    SummaryLayoutDecision, compute_active_outline_index, compute_summary_layout,
    render_thread_summary_overlay, timeline_has_turn_action,
};

pub(crate) mod cards;
pub(crate) use cards::render_pending_dock;
pub(crate) mod code_block;
mod file_changes_card;
pub(crate) mod inline_image;
mod message_time;
pub(crate) mod path_links;
pub(crate) mod process_fold;
pub(crate) mod table_scroll;
pub(crate) mod thread_search;
pub use thread_search::render_thread_search_bar;
mod turns;
mod virtualization;
mod work_log;
use cards::*;
use code_block::*;
pub(crate) use code_block::render_selectable_markdown_chunk_with_citations_and_paths;
use turns::*;
pub(crate) use turns::{
    AssistantTurnRenderOptions, render_assistant_turn_with_options, render_simple_user_bubble,
};
use work_log::*;
pub(crate) use work_log::render_standalone_tool_step_row;

/// Unified desktop chat & composer content max width (`800px`), giving generous editorial
/// side margins on wide displays while remaining fluid on narrower or docked layouts.
pub(crate) const CHAT_MAX_WIDTH: f32 = 800.0;

/// Shared horizontal gutter geometry consumed by both `render_messages_timeline` and
/// `render_composer` so message content and the input card remain pixel-aligned vertically
/// across empty threads, multi-turn dot rails, and Summary Panel expand/fold animations.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChatColumnGutters {
    pub available_chat_w: f32,
    pub timeline_scroll_pl: f32,
    pub composer_pl: f32,
    pub target_pr: f32,
    pub prev_pr: f32,
    pub summary_anim_gen: u64,
    pub summary_layout: SummaryLayoutDecision,
}

/// Collects `ApprovalCard` / `AskUserCard` item IDs anchored chronologically inside any
/// `AssistantTurn`'s `segments` via `TurnSegment::Interaction`.
pub(crate) fn collect_anchored_interaction_ids(
    timeline: &[TimelineItem],
) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    for item in timeline {
        if let TimelineItem::AssistantTurn { segments, .. } = item {
            for seg in segments {
                if let TurnSegment::Interaction { item_id } = seg {
                    ids.insert(item_id.clone());
                }
            }
        }
    }
    ids
}

/// Returns `true` when `item` renders as a visible top-level child inside `timeline-scroll`
/// (excluding pending composer-docked approval/plan cards and zero-change checkpoints).
pub(crate) fn is_timeline_visible_item(item: &TimelineItem) -> bool {
    !cards::is_pending_dock_item(item) && !item.is_empty_checkpoint()
}

/// Maps a raw `active_timeline` index to its visible child index inside `timeline-scroll`.
/// Anchored resolved interactions map to the visible index of their owning `AssistantTurn`.
/// Returns `None` when the item is hidden or docked above the composer.
pub(crate) fn visible_timeline_index(timeline: &[TimelineItem], raw_index: usize) -> Option<usize> {
    let item = timeline.get(raw_index)?;
    if !is_timeline_visible_item(item) {
        return None;
    }
    let anchored = collect_anchored_interaction_ids(timeline);
    let is_top_visible = |it: &TimelineItem| {
        is_timeline_visible_item(it)
            && !(matches!(
                it,
                TimelineItem::ApprovalCard { .. } | TimelineItem::AskUserCard { .. }
            ) && anchored.contains(it.id()))
    };
    let target_index = if !is_top_visible(item) {
        timeline.iter().position(|it| {
            matches!(it, TimelineItem::AssistantTurn { segments, .. } if segments.iter().any(|s| {
                matches!(s, TurnSegment::Interaction { item_id } if item_id == item.id())
            }))
        })?
    } else {
        raw_index
    };
    Some(
        timeline[..target_index]
            .iter()
            .filter(|it| is_top_visible(it))
            .count(),
    )
}

fn count_timeline_dots(items: &[TimelineItem]) -> usize {
    items
        .iter()
        .filter(|item| {
            is_timeline_visible_item(item)
                && matches!(
                    item,
                    TimelineItem::UserMessage { .. }
                        | TimelineItem::SessionHandoff { .. }
                        | TimelineItem::CheckpointMarker { .. }
                        | TimelineItem::ApprovalCard { .. }
                        | TimelineItem::AskUserCard { .. }
                        | TimelineItem::ProposedPlanCard { .. }
                        | TimelineItem::ScheduleProposalCard { .. }
                        | TimelineItem::ContextCompaction { .. }
                        | TimelineItem::ErrorBanner {
                            dismissed: false,
                            ..
                        }
                )
        })
        .count()
}

/// Computes the exact horizontal gutters shared by the messages scroll column and the composer.
pub(crate) fn compute_chat_column_gutters(
    store: &crate::state::DesktopStore,
    window: &Window,
) -> ChatColumnGutters {
    let items = store.active_timeline();
    let is_empty = items.is_empty();
    let win_insets = window_paddings(window);
    let viewport_w = f32::from(window.viewport_size().width)
        - f32::from(win_insets.left)
        - f32::from(win_insets.right);
    let left_chrome_w = crate::ui::sidebar::sidebar_width(store);
    let right_chrome_w = if store.right_dock_open { 410.0 } else { 0.0 };
    let available_chat_w = (viewport_w - left_chrome_w - right_chrome_w).max(320.0);
    let dock_open = store.right_dock_open;
    let summary_layout = compute_summary_layout(
        store.config.summary_panel_mode,
        available_chat_w,
        dock_open,
        store.summary_expand.narrow_overlay_expanded,
    );
    let prev_summary_layout = compute_summary_layout(
        store.summary_prev_mode,
        available_chat_w,
        dock_open,
        false,
    );
    if is_empty {
        return ChatColumnGutters {
            available_chat_w,
            timeline_scroll_pl: 20.0,
            composer_pl: 20.0,
            target_pr: 20.0,
            prev_pr: 20.0,
            summary_anim_gen: 0,
            summary_layout,
        };
    }

    let has_dot_rail = count_timeline_dots(items) >= 2;
    let timeline_scroll_pl = if has_dot_rail { 8.0 } else { 20.0 };
    // Matches `timeline-dot-rail` (24px) + `scroll_col.pl` (8px) = 32px exactly.
    let composer_pl = if has_dot_rail { 32.0 } else { 20.0 };
    let target_pr = if summary_layout.reserve_right_gutter {
        SUMMARY_GUTTER_EXPANDED_PX
    } else {
        SUMMARY_GUTTER_COMPACT_PX
    };
    let prev_pr = if store.summary_anim_generation == 0 {
        target_pr
    } else if prev_summary_layout.reserve_right_gutter {
        SUMMARY_GUTTER_EXPANDED_PX
    } else {
        SUMMARY_GUTTER_COMPACT_PX
    };
    ChatColumnGutters {
        available_chat_w,
        timeline_scroll_pl,
        composer_pl,
        target_pr,
        prev_pr,
        summary_anim_gen: store.summary_anim_generation,
        summary_layout,
    }
}

/// Maximum circular dots rendered simultaneously on the left timeline rail.
/// Longer conversations switch to a focus-centered sliding window with tapered edge dots.
const MAX_VISIBLE_DOTS: usize = 15;

#[derive(Clone)]
pub(super) struct TimelineDot {
    pub(super) scroll_idx: usize,
    pub(super) item_id: String,
    pub(super) heading: String,
    pub(super) preview: String,
    pub(super) time: Option<String>,
}

pub(super) fn timeline_dot_preview(value: &str) -> String {
    const MAX_CHARS: usize = 64;
    let mut chars = value.split_whitespace().flat_map(|word| word.chars().chain([' ']));
    let preview: String = chars.by_ref().take(MAX_CHARS).collect();
    let preview = preview.trim_end();
    if chars.any(|ch| !ch.is_whitespace()) {
        format!("{preview}…")
    } else {
        preview.to_owned()
    }
}

fn render_timeline_dot_tip(
    heading: &str,
    preview: &str,
    time: Option<&str>,
    palette: &DesktopPalette,
    window: &Window,
) -> AnyElement {
    let width = (window.viewport_size().width - px(56.)).clamp(px(100.), px(260.));
    v_flex()
        .id("timeline-dot-tooltip")
        .w(width)
        .min_w_0()
        .gap_1()
        .py_1()
        .test_support()
        .child(
            inline_label(heading.to_owned(), palette.fonts.xs, palette)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_secondary)
                .truncate(),
        )
        .when(!preview.is_empty(), |tip| {
            tip.child(
                inline_label(preview.to_owned(), palette.fonts.sm, palette)
                    .line_clamp(2)
                    .text_color(palette.text_primary),
            )
        })
        .when_some(time, |tip, time| {
            tip.child(
                inline_label(time.to_owned(), palette.fonts.xs, palette)
                    .text_color(palette.text_muted)
                    .truncate(),
            )
        })
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct VisibleDotSlot {
    dot_idx: usize,
    diameter_px: f32,
    dimmed: bool,
}

fn compute_visible_dot_window(
    total: usize,
    active_idx: usize,
    max_visible: usize,
) -> Vec<VisibleDotSlot> {
    if total == 0 || max_visible == 0 {
        return Vec::new();
    }
    if total <= max_visible {
        return (0..total)
            .map(|dot_idx| VisibleDotSlot {
                dot_idx,
                diameter_px: 7.0,
                dimmed: false,
            })
            .collect();
    }

    let clamped_active = active_idx.min(total - 1);
    let half = max_visible / 2;
    let max_start = total - max_visible;
    let start = clamped_active.saturating_sub(half).min(max_start);
    let end = start + max_visible;
    let has_more_above = start > 0;
    let has_more_below = end < total;
    let visible_len = end - start;

    (0..visible_len)
        .map(|pos| {
            let dot_idx = start + pos;
            if dot_idx == clamped_active {
                VisibleDotSlot {
                    dot_idx,
                    diameter_px: 7.0,
                    dimmed: false,
                }
            } else if (has_more_above && pos == 0) || (has_more_below && pos + 1 == visible_len) {
                VisibleDotSlot {
                    dot_idx,
                    diameter_px: 4.0,
                    dimmed: true,
                }
            } else if (has_more_above && pos == 1) || (has_more_below && pos + 2 == visible_len) {
                VisibleDotSlot {
                    dot_idx,
                    diameter_px: 5.5,
                    dimmed: true,
                }
            } else {
                VisibleDotSlot {
                    dot_idx,
                    diameter_px: 7.0,
                    dimmed: false,
                }
            }
        })
        .collect()
}

/// Computes the exact GPUI vertical scroll offset (`<= 0.0`) that places `item_top`
/// cleanly at `viewport_top + top_inset_px`, clamped within `[-max_y, 0.0]`.
pub(crate) fn compute_anchor_target_offset_y(
    viewport_top: f32,
    item_top: f32,
    top_inset_px: f32,
    max_y: f32,
) -> f32 {
    if max_y <= 0.0 {
        return 0.0;
    }
    (viewport_top + top_inset_px - item_top).clamp(-max_y, 0.0)
}

/// Computes `(target_offset_y, next_scrolled_up)` for aligning `scroll_idx` cleanly to
/// `top_inset_px` when item bounds have been measured. Returns `None` on unmeasured first frames.
pub(crate) fn compute_timeline_anchor_target(
    handle: &ScrollHandle,
    scroll_idx: usize,
    top_inset_px: f32,
) -> Option<(f32, bool)> {
    let max_y = f32::from(handle.max_offset().y);
    let viewport = handle.bounds();
    let item_bounds = handle.bounds_for_item(scroll_idx)?;
    if f32::from(viewport.size.height) <= 1.0 {
        return None;
    }
    let target_y = compute_anchor_target_offset_y(
        f32::from(viewport.top()),
        f32::from(item_bounds.top()),
        top_inset_px,
        max_y,
    );
    let next_scrolled_up = max_y > 40.0 && (max_y + target_y) > 48.0;
    Some((target_y, next_scrolled_up))
}

/// Scrolls the conversation timeline so `scroll_idx` aligns cleanly to the top reading inset
/// (never hiding its reply at the bottom of the viewport or ignoring already-visible items).
/// Returns whether the resulting scroll position is scrolled up from the bottom.
pub(crate) fn scroll_timeline_to_anchor(
    handle: &ScrollHandle,
    scroll_idx: usize,
    top_inset_px: f32,
) -> bool {
    if let Some((target_y, next_scrolled_up)) =
        compute_timeline_anchor_target(handle, scroll_idx, top_inset_px)
    {
        handle.set_offset(gpui_kit::point(px(0.0), px(target_y)));
        return next_scrolled_up;
    }
    let max_y = f32::from(handle.max_offset().y);
    handle.scroll_to_top_of_item(scroll_idx);
    let cur_y = f32::from(handle.offset().y);
    max_y > 40.0 && (max_y + cur_y) > 48.0
}

fn compute_active_dot_index_from_tops(
    item_visual_tops: &[f32],
    probe_rel_y: f32,
    at_bottom: bool,
) -> usize {
    if item_visual_tops.is_empty() {
        return 0;
    }
    if at_bottom {
        return item_visual_tops.len() - 1;
    }
    let mut active = 0usize;
    for (idx, &top_rel) in item_visual_tops.iter().enumerate() {
        if top_rel <= probe_rel_y {
            active = idx;
        } else {
            break;
        }
    }
    active
}

fn compute_active_dot_index(
    dots: &[TimelineDot],
    scroll_handle: &ScrollHandle,
    top_inset_px: f32,
) -> usize {
    if dots.is_empty() {
        return 0;
    }
    let max_y = f32::from(scroll_handle.max_offset().y);
    let offset_y = f32::from(scroll_handle.offset().y);
    let viewport = scroll_handle.bounds();
    let viewport_top = f32::from(viewport.top());
    let probe_rel_y = top_inset_px + 48.0;
    let at_bottom = max_y > 1.0 && (max_y + offset_y) <= 2.0;

    if f32::from(viewport.size.height) > 1.0 {
        let mut tops = Vec::with_capacity(dots.len());
        let mut all_present = true;
        for dot in dots {
            if let Some(b) = scroll_handle.bounds_for_item(dot.scroll_idx) {
                tops.push(f32::from(b.top()) + offset_y - viewport_top);
            } else {
                all_present = false;
                break;
            }
        }
        if all_present {
            return compute_active_dot_index_from_tops(&tops, probe_rel_y, at_bottom);
        }
    }

    if at_bottom {
        return dots.len() - 1;
    }
    let top_ix = scroll_handle.top_item();
    dots.iter()
        .rposition(|d| d.scroll_idx <= top_ix)
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub fn render_messages_timeline(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    summary_quick_add_input: &Entity<InputState>,
    thread_search_input: &Entity<InputState>,
    scroll_handle: &ScrollHandle,
    scrolling_to_bottom: bool,
    smooth_scroll_active: bool,
    timeline_alpha: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let (
        locale,
        active_thread_id,
        expanded_resolved_approvals,
        expanded_submitted_ask_users,
        session_changes_collapsed,
        active_diffs,
        workspace_files,
        active_room_config,
        project_root,
        awaiting_action,
        pending_action_members,
        has_unattributed_pending_action,
        scan,
        highlighter,
        focused_id,
        gutters,
        research_tier,
        research_challenges,
        research_source_count,
        timeline_scrolled_up,
        search_open,
        search_query,
        search_case_sensitive,
        search_scroll_seq,
        search_results,
        focused_outline_anchor_key,
        active_resume_pending,
        regeneratable_turn_id,
    ) = {
        let store = &app_state.read(cx).store;
        let locale = store.active_locale();
        let active_thread_id = store.active_thread_id.clone();
        let expanded_resolved_approvals = store.expanded_resolved_approvals.clone();
        let expanded_submitted_ask_users = store.expanded_submitted_ask_users.clone();
        let session_changes_collapsed = active_thread_id
            .as_deref()
            .is_some_and(|tid| store.session_changes_collapsed.contains(tid));
        let active_diffs = store.active_diffs().to_vec();
        let workspace_files = store.workspace_files.clone();
        let active_room_config = store
            .active_thread()
            .and_then(|t| t.room_config.clone());
        let project_root = store
            .active_workdir()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| store.active_project().map(|p| p.root_path.clone()));
        let all_items = store.active_timeline();
        let awaiting_action = timeline_has_turn_action(all_items);
        let mut pending_action_members = std::collections::HashSet::new();
        let mut has_unattributed_pending_action = false;
        for item in all_items {
            match item {
                TimelineItem::ApprovalCard {
                    resolution: None,
                    participant,
                    ..
                } => {
                    if let Some(tag) = participant {
                        pending_action_members.insert(tag.member_id.clone());
                    } else {
                        has_unattributed_pending_action = true;
                    }
                }
                TimelineItem::AskUserCard {
                    submitted: false,
                    participant,
                    ..
                } => {
                    if let Some(tag) = participant {
                        pending_action_members.insert(tag.member_id.clone());
                    } else {
                        has_unattributed_pending_action = true;
                    }
                }
                TimelineItem::ProposedPlanCard {
                    status: PlanStatus::Pending,
                    ..
                } => {
                    has_unattributed_pending_action = true;
                }
                _ => {}
            }
        }
        let highlighter = store.highlighter.clone();
        let focused_id = store.focused_timeline_item_id.clone();
        let gutters = compute_chat_column_gutters(store, window);
        let research_tier = store.active_research_tier();
        let research_challenges = store.active_research_challenges();
        let (research_source_count, has_deep_research_report) = if research_tier.is_active() {
            let snap = store.active_research_snapshot();
            (
                snap.sources.len(),
                research_tier == ResearchTier::Deep && snap.has_report(),
            )
        } else {
            (0, false)
        };
        let timeline_scrolled_up = store.timeline_scrolled_up;
        let search_open = store.thread_search.open;
        let search_query = store.thread_search.query.clone();
        let search_case_sensitive = store.thread_search.case_sensitive;
        let search_scroll_seq = store.thread_search.scroll_request_seq;
        let search_results = store.active_thread_search_results();
        let focused_outline_anchor_key = store.focused_outline_anchor_key.clone();
        let active_resume_pending = store
            .active_thread()
            .is_some_and(|t| t.resume_pending && !t.status.is_active_work());
        let active_search_scroll_idx = (search_open && !search_query.is_empty())
            .then(|| search_results.active_match().map(|m| m.visible_scroll_idx))
            .flatten();
        let scan = virtualization::scan_visible_timeline_metadata(
            all_items,
            &store.expanded_process_folds,
            focused_id.as_deref(),
            active_search_scroll_idx,
            has_deep_research_report,
            locale,
        );
        let regeneratable_turn_id = if active_room_config.is_none()
            && !store.active_thread().is_some_and(|t| t.status.is_active_work())
        {
            scan.final_completed_assistant_id
                .as_deref()
                .and_then(|latest_id| {
                    let turn_idx = all_items.iter().rposition(|item| {
                        matches!(
                            item,
                            TimelineItem::AssistantTurn {
                                id,
                                is_streaming: false,
                                ..
                            } if id == latest_id
                        )
                    })?;
                    let has_preceding_user = all_items[..turn_idx].iter().rev().any(|item| {
                        matches!(
                            item,
                            TimelineItem::UserMessage { text, chips, .. }
                                if !text.trim().is_empty() || !chips.is_empty()
                        )
                    });
                    has_preceding_user.then(|| latest_id.to_owned())
                })
        } else {
            None
        };
        (
            locale,
            active_thread_id,
            expanded_resolved_approvals,
            expanded_submitted_ask_users,
            session_changes_collapsed,
            active_diffs,
            workspace_files,
            active_room_config,
            project_root,
            awaiting_action,
            pending_action_members,
            has_unattributed_pending_action,
            scan,
            highlighter,
            focused_id,
            gutters,
            research_tier,
            research_challenges,
            research_source_count,
            timeline_scrolled_up,
            search_open,
            search_query,
            search_case_sensitive,
            search_scroll_seq,
            search_results,
            focused_outline_anchor_key,
            active_resume_pending,
            regeneratable_turn_id,
        )
    };
    let _ = research_tier;
    let virtualization::TimelineMetadataScan {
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
    } = scan;

    let virtual_state = window.use_keyed_state("timeline-virtual-window", cx, |_, _| {
        virtualization::TimelineVirtualState::default()
    });
    let (mounted_indices, placeholder_heights) = virtual_state.update(cx, |vs, _| {
        let mounted = vs.sync_and_plan(
            &virtualization::VirtualWindowInput {
                thread_id: active_thread_id.as_deref(),
                item_ids: &item_ids,
                estimated_heights: &estimated_heights,
                pinned_single: &pinned_single,
                pinned_neighborhoods: &pinned_neighborhoods,
                scrolling_to_bottom,
                timeline_scrolled_up,
                smooth_scroll_active,
            },
            scroll_handle,
            window,
        );
        let mut placeholders = std::collections::HashMap::new();
        for (idx, item_id) in item_ids.iter().enumerate() {
            if !mounted.contains(&idx) {
                placeholders.insert(idx, vs.placeholder_height(item_id, estimated_heights[idx]));
            }
        }
        (mounted, placeholders)
    });
    let (mut mounted_items, anchored_interactions) = {
        let store = &app_state.read(cx).store;
        virtualization::clone_mounted_timeline_slice(
            store.active_timeline(),
            &visible_raw_indices,
            &mounted_indices,
        )
    };

    // Shared horizontal gutter geometry (keeps timeline & composer strictly vertically aligned)
    let summary_layout = gutters.summary_layout;
    let target_pr = gutters.target_pr;
    let prev_pr = gutters.prev_pr;
    let summary_anim_gen = gutters.summary_anim_gen;
    let available_lane_w =
        (gutters.available_chat_w - gutters.composer_pl - gutters.target_pr).min(CHAT_MAX_WIDTH);
    let max_image_w = (available_lane_w - 32.0).clamp(180.0, 560.0);
    let timeline_scroll_y = f32::from(scroll_handle.offset().y);
    let top_inset_px = if search_open
        || summary_layout.effective_mode == SummaryPanelMode::Pill
        || (summary_layout.effective_mode == SummaryPanelMode::Expanded
            && !summary_layout.reserve_right_gutter)
    {
        56.0
    } else {
        24.0
    };
    let timeline_top_pad = px(top_inset_px);
    let heading_bounds: HeadingBoundsMap = window
        .use_keyed_state("timeline-outline-heading-bounds", cx, |_, _| {
            std::rc::Rc::new(std::cell::RefCell::new(HeadingBoundsStore::default()))
        })
        .read(cx)
        .clone();
    heading_bounds
        .borrow_mut()
        .sync_owner(reply_outline.as_ref().map(|o| o.turn_id.as_str()));
    let summary_overlay = render_thread_summary_overlay(
        app_state,
        summary_quick_add_input,
        summary_layout,
        scroll_handle,
        reply_outline.as_ref(),
        &heading_bounds,
        top_inset_px,
        palette,
        window,
        cx,
    );
    let has_summary_overlay = summary_overlay.is_some();
    let search_bar_el = search_open.then(|| {
        thread_search::render_thread_search_bar(
            app_state,
            thread_search_input,
            &search_results,
            palette,
            cx,
        )
        .into_any_element()
    });
    let viewport_w = f32::from(window.viewport_size().width);
    let (search_bar_top, search_bar_right) =
        if has_summary_overlay && !summary_layout.reserve_right_gutter {
            if viewport_w < 760.0 {
                (px(52.0), px(20.0))
            } else {
                (px(12.0), px(176.0))
            }
        } else {
            (px(12.0), px(target_pr.max(20.0)))
        };
    let search_ctx = thread_search::ThreadSearchViewContext {
        open: search_open,
        query: &search_query,
        case_sensitive: search_case_sensitive,
        scroll_request_seq: search_scroll_seq,
        results: &search_results,
        scroll_handle,
    };

    let total_dots = dots.len();
    let active_idx = if total_dots == 0 {
        0
    } else if let Some(idx) = focused_id
        .as_deref()
        .and_then(|fid| dots.iter().position(|d| d.item_id == fid))
    {
        idx
    } else {
        compute_active_dot_index(&dots, scroll_handle, top_inset_px)
    };

    let visible_slots = compute_visible_dot_window(total_dots, active_idx, MAX_VISIBLE_DOTS);

    // Minimalist monochrome dot colors matching active palette hairlines & ink
    let (dot_inactive, dot_dimmed, dot_hover, dot_active): (Hsla, Hsla, Hsla, Hsla) = (
        palette.border,
        palette.border_subtle,
        palette.text_muted,
        palette.text_secondary,
    );

    let st_scroll_sync = app_state.clone();
    let st_jump = app_state.clone();
    let rail_dots = dots.clone();
    let scroll_dots = dots.clone();
    let rail_handle = scroll_handle.clone();
    let scroll_check = scroll_handle.clone();
    let virtual_state_scroll = virtual_state.clone();
    let st_rail_wheel = app_state.clone();
    let scroll_outline = reply_outline.clone();
    let scroll_heading_bounds = heading_bounds.clone();
    let outline_measure_ctx = reply_outline.as_ref().map(|o| turns::HeadingOutlineMeasureContext {
        turn_id: o.turn_id.as_str(),
        bounds_map: &heading_bounds,
        scroll_handle,
        focused_anchor_key: focused_outline_anchor_key.as_deref(),
    });
    let max_y = f32::from(scroll_handle.max_offset().y);
    let cur_y = f32::from(scroll_handle.offset().y);
    let distance_from_bottom = (max_y + cur_y).max(0.0);
    let show_scroll_bottom = !scrolling_to_bottom
        && ((max_y > 40.0 && distance_from_bottom > 48.0) || timeline_scrolled_up);

    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_stretch()
        .overflow_hidden()
        .bg(palette.bg_canvas)
        .opacity(timeline_alpha)
        // Subtle edge dot rail (tucked compactly along the left margin)
        .when(total_dots >= 2, |this| {
            this.child(
                v_flex()
                    .id("timeline-dot-rail")
                    .w(px(24.0))
                    .h_full()
                    .min_h_0()
                    .flex_shrink_0()
                    .pl_1()
                    .pr_0p5()
                    .items_center()
                    .justify_center()
                    .opacity(0.55)
                    .hover(|s| s.opacity(1.0))
                    .on_scroll(move |event, _, cx| {
                        cx.stop_propagation();
                        let dy = f32::from(event.delta.pixel_delta(px(20.0)).y);
                        if dy.abs() < 4.0 || rail_dots.is_empty() {
                            return;
                        }
                        let next_idx = if dy < 0.0 {
                            (active_idx + 1).min(rail_dots.len() - 1)
                        } else {
                            active_idx.saturating_sub(1)
                        };
                        if next_idx != active_idx {
                            let target = &rail_dots[next_idx];
                            let (smooth_y, next_scrolled_up) =
                                match compute_timeline_anchor_target(
                                    &rail_handle,
                                    target.scroll_idx,
                                    top_inset_px,
                                ) {
                                    Some((y, up)) => (Some(y), up),
                                    None => (
                                        None,
                                        scroll_timeline_to_anchor(
                                            &rail_handle,
                                            target.scroll_idx,
                                            top_inset_px,
                                        ),
                                    ),
                                };
                            let id = target.item_id.clone();
                            st_rail_wheel.update(cx, |s, cx| {
                                s.store.focused_timeline_item_id = Some(id);
                                s.store.active_timeline_dot_idx = Some(next_idx);
                                s.store.pending_scroll_to_bottom = false;
                                s.store.pending_smooth_scroll_to_bottom = false;
                                s.store.pending_smooth_scroll_target_y = smooth_y;
                                s.store.timeline_scrolled_up = next_scrolled_up;
                                cx.notify();
                            });
                            cx.refresh_windows();
                        }
                    })
                    .child(
                        v_flex()
                            .gap_0p5()
                            .items_center()
                            .children(visible_slots.into_iter().map(|slot| {
                                let dot = &dots[slot.dot_idx];
                                let dot_idx = slot.dot_idx;
                                let is_active = dot_idx == active_idx;
                                let handle = scroll_handle.clone();
                                let st = app_state.clone();
                                let item_id = dot.item_id.clone();
                                let scroll_idx = dot.scroll_idx;
                                let tip_heading = format!("{} · {} / {}", dot.heading, dot_idx + 1, total_dots);
                                let tip_preview = dot.preview.clone();
                                let tip_time = dot.time.clone();
                                let tip_palette = *palette;
                                let group_name: SharedString =
                                    format!("tl-dot-grp-{scroll_idx}").into();

                                div()
                                    .id(ElementId::Name(
                                        format!("tl-dot-{scroll_idx}").into(),
                                    ))
                                    .group(group_name.clone())
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(move |window, cx| {
                                        let heading = tip_heading.clone();
                                        let preview = tip_preview.clone();
                                        let time = tip_time.clone();
                                        Tooltip::element(move |window, _| {
                                            render_timeline_dot_tip(&heading, &preview, time.as_deref(), &tip_palette, window)
                                        })
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        let (smooth_y, next_scrolled_up) =
                                            match compute_timeline_anchor_target(
                                                &handle,
                                                scroll_idx,
                                                top_inset_px,
                                            ) {
                                                Some((y, up)) => (Some(y), up),
                                                None => (
                                                    None,
                                                    scroll_timeline_to_anchor(
                                                        &handle,
                                                        scroll_idx,
                                                        top_inset_px,
                                                    ),
                                                ),
                                            };
                                        let id = item_id.clone();
                                        st.update(cx, |s, cx| {
                                            s.store.focused_timeline_item_id = Some(id);
                                            s.store.active_timeline_dot_idx = Some(dot_idx);
                                            s.store.pending_scroll_to_bottom = false;
                                            s.store.pending_smooth_scroll_to_bottom = false;
                                            s.store.pending_smooth_scroll_target_y = smooth_y;
                                            s.store.timeline_scrolled_up = next_scrolled_up;
                                            cx.notify();
                                        });
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        div()
                                            .size(px(slot.diameter_px))
                                            .rounded_full()
                                            .bg(if is_active {
                                                dot_active
                                            } else if slot.dimmed {
                                                dot_dimmed
                                            } else {
                                                dot_inactive
                                            })
                                            .when(!is_active, |circle| {
                                                circle.group_hover(group_name, |s| s.bg(dot_hover))
                                            }),
                                    )
                            })),
                    ),
            )
        })
        .child(
            // Fixed-height bounded flex viewport wrapper + native GPUI Kit vertical scrollbar
            // so the inner `overflow_y_scroll()` container always has bounded height and never
            // expands its flex row to match content height.
            v_flex()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .overflow_hidden()
                .when(!research_challenges.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .max_w(px(CHAT_MAX_WIDTH))
                            .mx_auto()
                            .pt_2()
                            .child(crate::ui::research_panel::render_challenge_notices(
                                app_state,
                                &research_challenges,
                                palette,
                                locale,
                                "tl",
                            )),
                    )
                })
                .child({
                    let mut date_dividers = date_dividers;
                    let mut rendered_rows: Vec<AnyElement> = Vec::with_capacity(item_ids.len());
                    for (idx, item_id) in item_ids.iter().enumerate() {
                        if let Some(item) = mounted_items.remove(&idx) {
                            let divider = date_dividers.remove(&idx);
                            let active_card_match = search_ctx.is_active_card_match(item.id());
                            let item_awaiting_action = if active_room_config.is_some()
                                && let TimelineItem::AssistantTurn {
                                    participant: Some(tag),
                                    ..
                                } = &item
                            {
                                has_unattributed_pending_action
                                    || pending_action_members.contains(&tag.member_id)
                            } else {
                                awaiting_action
                            };
                            let rendered_item = render_timeline_item(
                                app_state,
                                composer_input,
                                item,
                                item_awaiting_action,
                                active_thread_id.as_deref(),
                                active_room_config.as_ref(),
                                project_root.as_deref(),
                                &workspace_files,
                                &active_diffs,
                                session_changes_collapsed,
                                research_source_count,
                                report_cta_turn_id.as_deref(),
                                final_completed_assistant_id.as_deref(),
                                regeneratable_turn_id.as_deref(),
                                max_image_w,
                                timeline_scroll_y,
                                &expanded_resolved_approvals,
                                &expanded_submitted_ask_users,
                                &anchored_interactions,
                                Some(&search_ctx),
                                outline_measure_ctx,
                                &highlighter,
                                palette,
                                locale,
                                window,
                                cx,
                            );
                            rendered_rows.push(
                                v_flex()
                                    .when_some(divider, |row, (id, label)| {
                                        row.child(
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("message-date-{id}").into(),
                                                ))
                                                .w_full()
                                                .justify_center()
                                                .pb_4()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(label)
                                                .test_support(),
                                        )
                                    })
                                    .flex_shrink_0()
                                    .w_full()
                                    .max_w(px(CHAT_MAX_WIDTH))
                                    .mx_auto()
                                    .when(active_card_match, |row| {
                                        row.border_l_2()
                                            .border_color(palette.warning)
                                            .pl_2()
                                    })
                                    .child(rendered_item)
                                    .into_any_element(),
                            );
                        } else {
                            let ph_h = placeholder_heights
                                .get(&idx)
                                .copied()
                                .unwrap_or(96.0);
                            rendered_rows.push(
                                div()
                                    .id(ElementId::Name(format!("tl-ph-{item_id}").into()))
                                    .flex_shrink_0()
                                    .w_full()
                                    .max_w(px(CHAT_MAX_WIDTH))
                                    .mx_auto()
                                    .h(px(ph_h))
                                    .into_any_element(),
                            );
                        }
                    }
                    if active_resume_pending
                        && let Some(ref resume_tid) = active_thread_id
                    {
                        let tid_resume = resume_tid.clone();
                        let tid_full = resume_tid.clone();
                        let tid_dismiss = resume_tid.clone();
                        let st_resume = app_state.clone();
                        let st_full = app_state.clone();
                        let st_dismiss = app_state.clone();
                        rendered_rows.push(
                            v_flex()
                                .id(ElementId::Name(
                                    format!("interrupted-resume-card-{resume_tid}").into(),
                                ))
                                .flex_shrink_0()
                                .w_full()
                                .max_w(px(CHAT_MAX_WIDTH))
                                .mx_auto()
                                .px_4()
                                .py_3()
                                .gap_2()
                                .rounded_xl()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.warning.opacity(if palette.is_dark { 0.42 } else { 0.35 }))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::RotateCcw)
                                                .size(palette.icon(14.0))
                                                .text_color(palette.warning),
                                        )
                                        .child(
                                            inline_label(
                                                tr(
                                                    locale,
                                                    "Task interrupted by restart",
                                                    "任务因重启中断",
                                                ),
                                                palette.fonts.sm,
                                                palette,
                                            )
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(tr(
                                            locale,
                                            "Execution history before restart has been restored from the session log. Continue directly from the last checkpoint.",
                                            "已从会话日志恢复断点前的执行记录，可直接从上次进度继续执行。",
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .pt_0p5()
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("resume-task-btn-{resume_tid}").into(),
                                                ),
                                                tr(locale, "Resume task", "续跑任务"),
                                                ControlTone::Primary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .icon(LucideIcon::Play)
                                            .on_click(move |_, _, cx| {
                                                let tid = tid_resume.clone();
                                                st_resume.update(cx, |s, cx| {
                                                    s.resume_interrupted_thread(tid, false, cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!(
                                                        "resume-task-full-access-btn-{resume_tid}"
                                                    )
                                                    .into(),
                                                ),
                                                tr(
                                                    locale,
                                                    "Resume (Full Access)",
                                                    "免审批续跑",
                                                ),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .icon(LucideIcon::ShieldOff)
                                            .on_click(move |_, _, cx| {
                                                let tid = tid_full.clone();
                                                st_full.update(cx, |s, cx| {
                                                    s.resume_interrupted_thread(tid, true, cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("dismiss-resume-btn-{resume_tid}")
                                                        .into(),
                                                ),
                                                tr(locale, "Dismiss", "忽略"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let tid = tid_dismiss.clone();
                                                st_dismiss.update(cx, |s, cx| {
                                                    s.store.dismiss_interrupted_resume(&tid);
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                                .test_support()
                                .into_any_element(),
                        );
                    }
                    let scroll_col = v_flex()
                        .id("messages-timeline-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .on_scroll(move |_, window, cx| {
                            if virtual_state_scroll.read(cx).needs_refill(&scroll_check) {
                                window.refresh();
                            }
                            let cur_max_y = f32::from(scroll_check.max_offset().y);
                            let cur_off_y = f32::from(scroll_check.offset().y);
                            let next_scrolled_up =
                                cur_max_y > 40.0 && (cur_max_y + cur_off_y) > 48.0;
                            let next_active_dot = (!scroll_dots.is_empty()).then(|| {
                                compute_active_dot_index(&scroll_dots, &scroll_check, top_inset_px)
                            });
                            let next_active_outline = scroll_outline.as_ref().and_then(|o| {
                                compute_active_outline_index(
                                    o,
                                    &scroll_heading_bounds,
                                    &scroll_check,
                                    top_inset_px,
                                )
                            });
                            st_scroll_sync.update(cx, |s, cx| {
                                let mut changed = s.store.focused_timeline_item_id.take().is_some();
                                if s.store.focused_outline_anchor_key.take().is_some() {
                                    changed = true;
                                }
                                if s.store.timeline_scrolled_up != next_scrolled_up {
                                    s.store.timeline_scrolled_up = next_scrolled_up;
                                    changed = true;
                                }
                                if s.store.active_timeline_dot_idx != next_active_dot {
                                    s.store.active_timeline_dot_idx = next_active_dot;
                                    changed = true;
                                }
                                if next_active_outline.is_some()
                                    && s.store.active_outline_heading_idx != next_active_outline
                                {
                                    s.store.active_outline_heading_idx = next_active_outline;
                                    changed = true;
                                }
                                if changed {
                                    cx.notify();
                                }
                            });
                        })
                        .pl(px(gutters.timeline_scroll_pl))
                        .pr(px(target_pr))
                        .pt(timeline_top_pad)
                        .pb_12()
                        .gap_5()
                        .children(rendered_rows);
                    if (target_pr - prev_pr).abs() > 0.5 {
                        motion::animate_summary_gutter(
                            scroll_col,
                            prev_pr,
                            target_pr,
                            ElementId::Name(
                                format!("anim-tl-summary-gutter-{summary_anim_gen}").into(),
                            ),
                        )
                        .into_any_element()
                    } else {
                        scroll_col.into_any_element()
                    }
                })
                // Soft bottom fade scrim dissolving scrolled content cleanly into the composer area
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(36.0))
                        .bg(linear_gradient(
                            180.0,
                            linear_color_stop(palette.bg_canvas.opacity(0.0), 0.0),
                            linear_color_stop(palette.bg_canvas, 1.0),
                        )),
                )
                .vertical_scrollbar(scroll_handle)
                // Codex-inspired top-right floating Summary Card / Compact Pill (painted above scrim)
                .when_some(summary_overlay, |wrap, overlay| {
                    wrap.child(
                        div()
                            .absolute()
                            .top_3()
                            .bottom_3()
                            .right_5()
                            .flex()
                            .flex_col()
                            .items_end()
                            .child(overlay),
                    )
                })
                // Floating in-conversation search bar (`Ctrl+F` / `Cmd+F`), positioned clear of the Summary overlay
                .when_some(search_bar_el, |wrap, bar| {
                    wrap.child(
                        div()
                            .absolute()
                            .top(search_bar_top)
                            .right(search_bar_right)
                            .child(bar),
                    )
                })
                // Floating scroll-to-bottom button centered along the conversation & composer axis,
                // elevated cleanly above the bottom fade scrim without shifting scroll layout.
                .when(show_scroll_bottom, |wrap| {
                    let label = t(locale, UiText::ScrollToBottom);
                    let btn_size = palette.controls.default_h;
                    let border_idle = floating_bubble_border(palette);
                    wrap.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_2()
                            .pl(px(gutters.timeline_scroll_pl))
                            .pr(px(target_pr))
                            .flex()
                            .justify_center()
                            .child(
                                Button::new("tl-scroll-bottom")
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .foreground(palette.text_primary)
                                            .hover(palette.bg_row_hover)
                                            .active(palette.bg_row_active),
                                    )
                                    .with_size(Size::Small)
                                    .cursor_pointer()
                                    .p_0()
                                    .min_w(px(0.0))
                                    .size(btn_size)
                                    .rounded(ButtonRounded::Size(btn_size / 2.0))
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(border_idle)
                                    .shadow(floating_bubble_shadow(palette))
                                    .child(
                                        Icon::new(LucideIcon::ArrowDown)
                                            .size(palette.icon(14.5))
                                            .text_color(palette.text_secondary),
                                    )
                                    .accessibility_label(label)
                                    .tooltip(label)
                                    .on_click(move |_, _, cx| {
                                        st_jump.update(cx, |s, cx| {
                                            s.store.focused_timeline_item_id = None;
                                            s.store.active_timeline_dot_idx =
                                                total_dots.checked_sub(1);
                                            s.store.timeline_scrolled_up = false;
                                            s.store.pending_smooth_scroll_target_y = None;
                                            s.store.pending_smooth_scroll_to_bottom = true;
                                            cx.notify();
                                        });
                                        cx.refresh_windows();
                                    }),
                            ),
                    )
                }),
        )
}

/// Calm centered Welcome Hero sitting directly above the empty-thread Composer:
/// Welcoming title + quiet active workspace path subtitle.
pub fn render_empty_hero_header(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let project_subtitle = if let Some(proj) = store.active_project() {
        if let Some(host) = proj.remote_host_id.as_deref().filter(|h| !h.trim().is_empty()) {
            format!("{host} · {}", proj.root_path)
        } else {
            store
                .active_workdir()
                .as_deref()
                .map(crate::infra::git::shorten_display_path)
                .unwrap_or_else(|| proj.root_path.clone())
        }
    } else if store.draft_execution_location == crate::domain::ExecutionLocationKind::RemoteSsh {
        match store.draft_remote_host.as_deref() {
            Some(host) => match locale {
                Locale::ZhCn => format!("远程临时工作空间 · {host}"),
                Locale::EnUs => format!("Remote temporary workspace · {host}"),
            },
            None => tr(
                locale,
                "Remote SSH · Temporary session workspace",
                "远程 SSH · 临时会话工作空间",
            )
            .to_owned(),
        }
    } else if let Some(scratch) = store.active_workdir() {
        let short = crate::infra::git::shorten_display_path(&scratch);
        match locale {
            Locale::ZhCn => format!("临时工作空间 · {short}"),
            Locale::EnUs => format!("Temporary workspace · {short}"),
        }
    } else {
        tr(
            locale,
            "Temporary workspace · ~/.qioqio/workspaces",
            "临时工作空间 · ~/.qioqio/workspaces",
        )
        .to_owned()
    };

    let schedule_guided = store.is_active_schedule_guided();
    let hero_heading = if schedule_guided {
        tr(
            locale,
            "What would you like to schedule?",
            "说说你想定时做什么",
        )
    } else {
        t(locale, UiText::HeroWelcomeTitle)
    };
    let hero_sub = if schedule_guided {
        tr(
            locale,
            "Describe frequency and goal in plain language. A review card will be created before activating.",
            "用自然语言说明频率与任务内容，我会整理成审核卡片供你确认后再启用。",
        )
        .to_owned()
    } else {
        project_subtitle
    };

    motion::animate_message_enter(
        v_flex()
            .w_full()
            .items_center()
            .pb_5()
            .gap_2()
            .child(
                div()
                    .text_size(palette.fonts.hero)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(hero_heading),
            )
            .child(
                h_flex()
                    .id("hero-start-without-project")
                    .px_2p5()
                    .py_0p5()
                    .items_center()
                    .child(
                        div()
                            .max_w(px(520.0))
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(hero_sub),
                    )
                    .test_support(),
            ),
        "anim-empty-hero",
    )
}

/// Empty-thread setup shortcut for external agents and developer-only preview chips.
pub fn render_empty_quick_actions(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let dev_mock = store.dev_mock_mode || DesktopConfig::dev_mock_enabled();
    let backend = store.active_agent_backend;
    // A successful handshake can use the external agent's default model even when
    // the agent does not expose a list of model choices.
    let needs_agent_setup = !dev_mock
        && backend != AgentBackend::Native
        && (!store.acp_config_options.contains_key(&backend)
            || store.acp_probe_errors.contains_key(&backend));
    let primary_state = app_state.clone();

    let quick_chips = [
        (tr(locale, "Streaming", "流式输出"), PresetId::ActiveStreamingTurn),
        (tr(locale, "Tool Storm", "并发工具"), PresetId::ToolExecutionStorm),
        (tr(locale, "Approval", "审批拦截"), PresetId::PendingHighRiskApproval),
        (tr(locale, "Plan", "方案评审"), PresetId::PlanModeReview),
        (tr(locale, "Multi-Diff", "多文件变更"), PresetId::MultiFileDiffAndCheckpoints),
    ];

    let schedule_guided = store.is_active_schedule_guided();
    let schedule_starters =
        crate::state::app_state::schedule_conversation::schedule_starter_examples(locale);

    if !needs_agent_setup && !dev_mock && !schedule_guided {
        return div().into_any_element();
    }

    v_flex()
        .w_full()
        .max_w(px(CHAT_MAX_WIDTH))
        .mx_auto()
        .items_center()
        .pt_3p5()
        .gap_2p5()
        .when(schedule_guided, |col| {
            col.child(
                v_flex()
                    .id("empty-schedule-starters")
                    .w_full()
                    .max_w(px(640.0))
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "Or pick a common schedule to start:",
                                "点选一个常见定时场景直接开始：",
                            )),
                    )
                    .children(schedule_starters.into_iter().map(|starter| {
                        let st = app_state.clone();
                        let prompt = starter.prompt.to_owned();
                        h_flex()
                            .id(starter.id)
                            .w_full()
                            .min_w_0()
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .px_2p5()
                            .py_2()
                            .rounded_lg()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                let text = prompt.clone();
                                st.update(cx, |s, cx| {
                                    s.submit_conversational_schedule_message(text, cx);
                                });
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(starter.title),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(starter.prompt),
                                    ),
                            )
                            .child(
                                Icon::new(LucideIcon::ArrowRight)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.text_muted)
                                    .flex_shrink_0(),
                            )
                            .test_support()
                    }))
                    .test_support(),
            )
        })
        .when(needs_agent_setup, |col| {
            col.child(
                h_flex()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap_3()
                    .child(
                        action_button(
                            "empty-starter-0",
                            tr(locale, "Set up this Agent", "设置当前 Agent"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::SquareTerminal))
                        .on_click(move |_, _, cx| {
                            primary_state.update(cx, |s, cx| {
                                s.store.integrations_tab = crate::state::IntegrationsTab::Agents;
                                s.store.navigate_to_settings_tab(SettingsTab::Extensions, 0.0, false);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_integrations(cx);
                                }
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
        .when(dev_mock, |col| {
            col.child(
                v_flex()
                    .pt_1()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(t(locale, UiText::HeroQuickMockLabel)),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap_4()
                            .children(quick_chips.into_iter().map(|(label, preset)| {
                                let st = app_state.clone();
                                div()
                                    .id(ElementId::Name(
                                        format!("empty-chip-{preset:?}").into(),
                                    ))
                                    .cursor_pointer()
                                    .py_0p5()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.warning)
                                    .hover(|s| s.text_color(palette.accent))
                                    .on_click(move |_, _, cx| {
                                        st.update(cx, |s, cx| {
                                            s.store.apply_preset(preset);
                                            cx.notify();
                                        });
                                    })
                                    .child(label)
                                    .test_support()
                            })),
                    ),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_item(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    item: TimelineItem,
    awaiting_action: bool,
    active_thread_id: Option<&str>,
    room_config: Option<&RoomConfig>,
    project_root: Option<&str>,
    workspace_files: &[String],
    active_diffs: &[DiffFile],
    session_changes_collapsed: bool,
    research_source_count: usize,
    report_cta_turn_id: Option<&str>,
    session_changes_turn_id: Option<&str>,
    regeneratable_turn_id: Option<&str>,
    max_image_w: f32,
    timeline_scroll_y: f32,
    expanded_resolved_approvals: &std::collections::HashSet<String>,
    expanded_submitted_ask_users: &std::collections::HashSet<String>,
    anchored_interactions: &std::collections::HashMap<String, TimelineItem>,
    search_ctx: Option<&thread_search::ThreadSearchViewContext<'_>>,
    outline_ctx: Option<turns::HeadingOutlineMeasureContext<'_>>,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let item_id = match &item {
        TimelineItem::UserMessage { id, .. }
        | TimelineItem::SessionHandoff { id, .. }
        | TimelineItem::AssistantTurn { id, .. }
        | TimelineItem::CheckpointMarker { id, .. }
        | TimelineItem::ApprovalCard { id, .. }
        | TimelineItem::AskUserCard { id, .. }
        | TimelineItem::ProposedPlanCard { id, .. }
        | TimelineItem::ScheduleProposalCard { id, .. }
        | TimelineItem::ContextCompaction { id, .. }
        | TimelineItem::ErrorBanner { id, .. } => id.clone(),
    };
    let el: AnyElement = match item {
        TimelineItem::UserMessage {
            id,
            text,
            chips,
            timestamp,
            target_member_handles,
        } => render_user_message(
            app_state,
            composer_input,
            &id,
            &text,
            &chips,
            &target_member_handles,
            room_config,
            project_root,
            &timestamp,
            search_ctx,
            palette,
            locale,
            window,
            cx,
        )
        .into_any_element(),
        TimelineItem::SessionHandoff {
            id,
            from_backend,
            to_backend,
            source_title,
            message_count,
            turn_count,
            payload,
            status,
            timestamp,
            expanded,
            ..
        } => render_session_handoff_card(
            app_state,
            &id,
            from_backend,
            to_backend,
            &source_title,
            message_count,
            turn_count,
            &payload,
            status,
            &timestamp,
            expanded,
            palette,
            locale,
        )
        .into_any_element(),
        TimelineItem::AssistantTurn {
            id,
            model_id,
            agent_backend,
            participant,
            task_worktree_id,
            thinking,
            work_log,
            work_log_collapsed,
            markdown,
            segments,
            is_streaming,
            duration_ms,
            tokens_in,
            tokens_out,
            cached_tokens,
            cost_usd,
        } => {
            let session_changes_card = if !is_streaming
                && session_changes_turn_id == Some(id.as_str())
            {
                let entries = file_changes_card::collect_session_changed_files(
                    active_diffs,
                    &work_log,
                    project_root,
                );
                (!entries.is_empty()).then(|| {
                    file_changes_card::render_session_file_changes_card(
                        app_state,
                        &id,
                        active_thread_id,
                        entries,
                        session_changes_collapsed,
                        palette,
                        locale,
                    )
                })
            } else {
                None
            };
            let anchored_view = turns::AnchoredInteractionsView {
                items: anchored_interactions,
                expanded_resolved_approvals,
                expanded_submitted_ask_users,
            };
            render_assistant_turn(
                app_state,
                &id,
                &model_id,
                agent_backend,
                participant.as_ref(),
                task_worktree_id.as_deref(),
                active_thread_id,
                room_config,
                thinking,
                work_log,
                work_log_collapsed,
                &markdown,
                segments,
                project_root,
                workspace_files,
                session_changes_card,
                &anchored_view,
                is_streaming,
                awaiting_action,
                duration_ms,
                tokens_in,
                tokens_out,
                cached_tokens,
                cost_usd,
                research_source_count,
                report_cta_turn_id == Some(id.as_str()),
                regeneratable_turn_id == Some(id.as_str()),
                max_image_w,
                search_ctx,
                outline_ctx,
                highlighter,
                palette,
                locale,
                window,
                cx,
            )
            .into_any_element()
        }
        TimelineItem::CheckpointMarker {
            id,
            turn_index,
            git_ref,
            files_changed,
            added,
            removed,
            summary,
        } => render_checkpoint_marker(
            app_state,
            &id,
            turn_index,
            &git_ref,
            files_changed,
            added,
            removed,
            &summary,
            palette,
            locale,
        )
        .into_any_element(),
        TimelineItem::ApprovalCard {
            id,
            tier,
            tool_name,
            target,
            preview,
            reason,
            resolution,
            participant,
        } => {
            let store = &app_state.read(cx).store;
            render_approval_card_item(
                app_state,
                &id,
                tier,
                &tool_name,
                &target,
                &preview,
                &reason,
                resolution,
                participant.as_ref(),
                store.supports_session_approval(&id),
                store.supports_session_all_approval(&id),
                expanded_resolved_approvals.contains(&id),
                palette,
                locale,
            )
            .into_any_element()
        }
        TimelineItem::AskUserCard {
            id,
            question,
            options,
            selected_ids,
            multi_select,
            custom_note,
            submitted,
            participant,
        } => render_ask_user_card(
            app_state,
            &id,
            &question,
            &options,
            &selected_ids,
            multi_select,
            &custom_note,
            submitted,
            participant.as_ref(),
            expanded_submitted_ask_users.contains(&id),
            palette,
            locale,
        ),
        TimelineItem::ProposedPlanCard {
            id,
            title,
            markdown,
            steps,
            status,
        } => render_plan_card(
            app_state,
            &id,
            &title,
            &markdown,
            &steps,
            status,
            max_image_w,
            highlighter,
            palette,
            locale,
        )
        .into_any_element(),
        TimelineItem::ScheduleProposalCard {
            id,
            draft,
            status,
            created_schedule_id,
            error,
            tweaks_expanded,
            revised,
        } => {
            let store = &app_state.read(cx).store;
            let created_schedule_runnable = created_schedule_id
                .as_deref()
                .and_then(|sid| store.scheduled_tasks.iter().find(|t| t.id == sid))
                .map(|t| {
                    !crate::ui::schedules_page::actions::busy(t)
                        && !store.schedule_mutations_in_flight.contains(&t.id)
                });
            render_schedule_proposal_card(
                app_state,
                &id,
                &draft,
                status,
                created_schedule_id.as_deref(),
                created_schedule_runnable,
                error.as_deref(),
                tweaks_expanded,
                revised,
                palette,
                locale,
            )
            .into_any_element()
        }
        TimelineItem::ContextCompaction {
            id,
            checkpoint_event_id,
            summary,
            before_messages,
            after_messages,
            before_estimated_tokens,
            after_estimated_tokens,
            timestamp,
            expanded,
        } => render_context_compaction_card(
            app_state,
            &id,
            &checkpoint_event_id,
            &summary,
            before_messages,
            after_messages,
            before_estimated_tokens,
            after_estimated_tokens,
            &timestamp,
            expanded,
            palette,
            locale,
        )
        .into_any_element(),
        TimelineItem::ErrorBanner {
            id,
            error_kind,
            title,
            detail,
            recoverable,
            dismissed,
        } => {
            if dismissed {
                div().into_any_element()
            } else {
                render_error_banner(
                    app_state,
                    &id,
                    error_kind,
                    &title,
                    &detail,
                    recoverable,
                    timeline_scroll_y,
                    palette,
                    locale,
                )
                .into_any_element()
            }
        }
    };
    motion::animate_message_enter(el, ElementId::Name(format!("anim-msg-{item_id}").into()))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_window_shows_all_for_short_conversations() {
        let slots = compute_visible_dot_window(6, 3, MAX_VISIBLE_DOTS);
        assert_eq!(slots.len(), 6);
        assert!(slots.iter().all(|s| s.diameter_px == 7.0 && !s.dimmed));
    }

    #[test]
    fn dot_window_slides_and_tapers_for_long_conversations() {
        // Middle of a 60-turn conversation: both top and bottom edges taper
        let mid = compute_visible_dot_window(60, 30, 15);
        assert_eq!(mid.len(), 15);
        assert_eq!(mid[0].dot_idx, 23);
        assert_eq!(mid[14].dot_idx, 37);
        assert_eq!(mid[0].diameter_px, 4.0);
        assert_eq!(mid[1].diameter_px, 5.5);
        assert_eq!(mid[7].dot_idx, 30);
        assert_eq!(mid[7].diameter_px, 7.0);
        assert_eq!(mid[13].diameter_px, 5.5);
        assert_eq!(mid[14].diameter_px, 4.0);

        // Near top: no top taper, bottom tapers
        let top = compute_visible_dot_window(60, 0, 15);
        assert_eq!(top[0].dot_idx, 0);
        assert_eq!(top[0].diameter_px, 7.0);
        assert_eq!(top[14].diameter_px, 4.0);

        // Near bottom: top tapers, active bottom dot stays full 7px
        let bottom = compute_visible_dot_window(60, 59, 15);
        assert_eq!(bottom[0].dot_idx, 45);
        assert_eq!(bottom[0].diameter_px, 4.0);
        assert_eq!(bottom[14].dot_idx, 59);
        assert_eq!(bottom[14].diameter_px, 7.0);
    }

    #[test]
    fn anchor_target_offset_aligns_to_top_inset_and_clamps() {
        // Item 0 sits at viewport_top + top_inset_px -> offset 0.0
        assert_eq!(compute_anchor_target_offset_y(100.0, 124.0, 24.0, 2000.0), 0.0);
        // Middle item at 1500px -> scrolls to exact top inset (100 + 24 - 1500 = -1376)
        assert_eq!(
            compute_anchor_target_offset_y(100.0, 1500.0, 24.0, 2000.0),
            -1376.0
        );
        // Near-bottom item beyond max_y -> clamps cleanly to -max_y
        assert_eq!(
            compute_anchor_target_offset_y(100.0, 2400.0, 24.0, 2000.0),
            -2000.0
        );
        // Non-scrollable conversation -> always 0.0
        assert_eq!(compute_anchor_target_offset_y(100.0, 300.0, 24.0, 0.0), 0.0);
    }

    #[test]
    fn active_dot_tracks_real_item_tops_for_uneven_turns() {
        // Turn 0 has a 4000px reply; turns 1..3 are short near the bottom.
        // At scroll y = -2000px, turn 0 is at -1976px and turn 1 is still at +2024px.
        let tops = [-1976.0, 2024.0, 2180.0, 2320.0];
        assert_eq!(compute_active_dot_index_from_tops(&tops, 72.0, false), 0);

        // Once turn 1 crosses the top reading line, active dot advances to 1.
        let tops_turn1 = [-4050.0, 32.0, 188.0, 328.0];
        assert_eq!(
            compute_active_dot_index_from_tops(&tops_turn1, 72.0, false),
            1
        );

        // At exact bottom of conversation, highlights final anchor even if short.
        let tops_bottom = [-4200.0, -200.0, 120.0, 260.0];
        assert_eq!(
            compute_active_dot_index_from_tops(&tops_bottom, 72.0, true),
            3
        );
    }
}
