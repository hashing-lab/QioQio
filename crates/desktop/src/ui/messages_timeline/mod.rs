use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::{TableData, TextView as BaseTextView};
use gpui_kit::component::input::{InputState, TextareaState};
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex, window_paddings};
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
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::infra::service::AgentBackend;
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{AppState, PrimaryMode, ResourcesTab, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
pub use crate::ui::code_view::{render_selectable_code_body, render_treesitter_code_card};
use crate::ui::controls::{ControlSize, ControlTone, action_button};
use crate::ui::motion;
use crate::ui::summary_panel::{
    SUMMARY_GUTTER_COMPACT_PX, SUMMARY_GUTTER_EXPANDED_PX, SummaryLayoutDecision,
    compute_summary_layout, render_thread_summary_overlay, timeline_has_turn_action,
};

mod cards;
pub(crate) mod code_block;
mod turns;
mod work_log;
use cards::*;
use code_block::*;
use turns::*;
use work_log::*;

/// Unified desktop chat & composer content max width (`800px`), giving generous editorial
/// side margins on wide displays while remaining fluid on narrower or docked layouts.
pub(crate) const CHAT_MAX_WIDTH: f32 = 800.0;

/// Shared horizontal gutter geometry consumed by both `render_messages_timeline` and
/// `render_composer` so message content and the input card remain pixel-aligned vertically
/// across empty threads, multi-turn dot rails, and Summary Panel expand/fold animations.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChatColumnGutters {
    pub timeline_scroll_pl: f32,
    pub composer_pl: f32,
    pub target_pr: f32,
    pub prev_pr: f32,
    pub summary_anim_gen: u64,
    pub summary_layout: SummaryLayoutDecision,
}

fn count_timeline_dots(items: &[TimelineItem]) -> usize {
    items
        .iter()
        .filter(|item| {
            matches!(
                item,
                TimelineItem::UserMessage { .. }
                    | TimelineItem::SessionHandoff { .. }
                    | TimelineItem::CheckpointMarker { .. }
                    | TimelineItem::ApprovalCard { .. }
                    | TimelineItem::ProposedPlanCard { .. }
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
    let left_chrome_w = if store.sidebar_open { 264.0 } else { 0.0 };
    let right_chrome_w = if store.approvals_drawer_open {
        380.0
    } else if store.right_dock_open {
        410.0
    } else {
        0.0
    };
    let available_chat_w = (viewport_w - left_chrome_w - right_chrome_w).max(320.0);
    let dock_or_drawer_open = store.right_dock_open || store.approvals_drawer_open;
    let summary_layout = compute_summary_layout(
        store.config.summary_panel_mode,
        available_chat_w,
        dock_or_drawer_open,
        store.summary_expand.narrow_overlay_expanded,
    );
    let prev_summary_layout = compute_summary_layout(
        store.summary_prev_mode,
        available_chat_w,
        dock_or_drawer_open,
        false,
    );
    if is_empty {
        return ChatColumnGutters {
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
struct TimelineDot {
    scroll_idx: usize,
    item_id: String,
    tooltip: String,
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

pub fn render_messages_timeline(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    summary_quick_add_input: &Entity<InputState>,
    scroll_handle: &ScrollHandle,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let project_root = store.active_project().map(|p| p.root_path.clone());
    let items: Vec<TimelineItem> = store.active_timeline().to_vec();
    let highlighter = store.highlighter.clone();
    let focused_id = store.focused_timeline_item_id.clone();
    let awaiting_action = timeline_has_turn_action(&items);

    // Shared horizontal gutter geometry (keeps timeline & composer strictly vertically aligned)
    let gutters = compute_chat_column_gutters(store, window);
    let summary_layout = gutters.summary_layout;
    let target_pr = gutters.target_pr;
    let prev_pr = gutters.prev_pr;
    let summary_anim_gen = gutters.summary_anim_gen;
    let timeline_top_pad = if summary_layout.effective_mode == SummaryPanelMode::Pill
        || (summary_layout.effective_mode == SummaryPanelMode::Expanded
            && !summary_layout.reserve_right_gutter)
    {
        px(52.0)
    } else {
        px(24.0)
    };
    let summary_overlay = render_thread_summary_overlay(
        app_state,
        summary_quick_add_input,
        summary_layout,
        scroll_handle,
        palette,
        window,
        cx,
    );

    let mut prompt_num = 0usize;
    let dots: Vec<TimelineDot> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match item {
            TimelineItem::UserMessage { id, text, .. } => {
                prompt_num += 1;
                let snippet: String = text.chars().take(60).collect();
                Some(TimelineDot {
                    scroll_idx: idx,
                    item_id: id.clone(),
                    tooltip: match locale {
                        Locale::EnUs => format!("Prompt #{prompt_num} · {snippet}"),
                        Locale::ZhCn => format!("提问 #{prompt_num} · {snippet}"),
                    },
                })
            }
            TimelineItem::SessionHandoff {
                id,
                from_backend,
                to_backend,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!(
                    "{} · {} → {}",
                    tr(locale, "Session Handoff", "会话交接"),
                    from_backend.display_name(),
                    to_backend.display_name()
                ),
            }),
            TimelineItem::CheckpointMarker {
                id,
                turn_index,
                summary,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: match locale {
                    Locale::EnUs => format!("Checkpoint #{turn_index} · {summary}"),
                    Locale::ZhCn => format!("检查点 #{turn_index} · {summary}"),
                },
            }),
            TimelineItem::ApprovalCard { id, tool_name, .. } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("{} · {tool_name}", tr(locale, "Approval", "审批")),
            }),
            TimelineItem::AskUserCard { id, question, .. } => {
                let snippet: String = question.chars().take(54).collect();
                Some(TimelineDot {
                    scroll_idx: idx,
                    item_id: id.clone(),
                    tooltip: format!("{} · {snippet}", tr(locale, "Question", "提问")),
                })
            }
            TimelineItem::ProposedPlanCard { id, title, .. } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("{} · {title}", tr(locale, "Plan", "方案")),
            }),
            TimelineItem::ContextCompaction {
                id,
                before_messages,
                after_messages,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!(
                    "{} · {before_messages} → {after_messages}",
                    tr(locale, "Context Compaction", "上下文压缩")
                ),
            }),
            TimelineItem::ErrorBanner {
                id,
                title,
                dismissed: false,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("{} · {title}", tr(locale, "Error", "错误")),
            }),
            TimelineItem::AssistantTurn { .. }
            | TimelineItem::ErrorBanner {
                dismissed: true, ..
            } => None,
        })
        .collect();

    let total_dots = dots.len();
    let active_idx = if total_dots == 0 {
        0
    } else if let Some(idx) = focused_id
        .as_deref()
        .and_then(|fid| dots.iter().position(|d| d.item_id == fid))
    {
        idx
    } else {
        let max_y = f32::from(scroll_handle.max_offset().y);
        if max_y > 1.0 {
            let cur_y = (-f32::from(scroll_handle.offset().y)).clamp(0.0, max_y);
            let ratio = (cur_y / max_y).clamp(0.0, 1.0);
            ((ratio * (total_dots.saturating_sub(1)) as f32).round() as usize)
                .min(total_dots.saturating_sub(1))
        } else {
            0
        }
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
    let rail_handle = scroll_handle.clone();
    let scroll_check = scroll_handle.clone();
    let st_rail_wheel = app_state.clone();
    let locale = app_state.read(cx).store.active_locale();
    let max_y = f32::from(scroll_handle.max_offset().y);
    let cur_y = f32::from(scroll_handle.offset().y);
    let distance_from_bottom = (max_y + cur_y).max(0.0);
    let show_scroll_bottom = (max_y > 40.0 && distance_from_bottom > 48.0) || store.timeline_scrolled_up;
    let jump_handle = scroll_handle.clone();

    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_stretch()
        .overflow_hidden()
        .bg(palette.bg_canvas)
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
                        let dy = f32::from(event.delta.pixel_delta(px(20.0)).y);
                        if dy.abs() < 0.5 || rail_dots.is_empty() {
                            return;
                        }
                        let next_idx = if dy < 0.0 {
                            (active_idx + 1).min(rail_dots.len() - 1)
                        } else {
                            active_idx.saturating_sub(1)
                        };
                        if next_idx != active_idx {
                            let target = &rail_dots[next_idx];
                            rail_handle.scroll_to_item(target.scroll_idx);
                            let id = target.item_id.clone();
                            st_rail_wheel.update(cx, |s, cx| {
                                s.store.focused_timeline_item_id = Some(id);
                                cx.notify();
                            });
                        }
                    })
                    .child(
                        v_flex()
                            .gap_0p5()
                            .items_center()
                            .children(visible_slots.into_iter().map(|slot| {
                                let dot = &dots[slot.dot_idx];
                                let is_active = slot.dot_idx == active_idx;
                                let handle = scroll_handle.clone();
                                let st = app_state.clone();
                                let item_id = dot.item_id.clone();
                                let scroll_idx = dot.scroll_idx;
                                let tip = format!(
                                    "{} / {} · {}",
                                    slot.dot_idx + 1,
                                    total_dots,
                                    dot.tooltip
                                );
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
                                        Tooltip::new(tip.clone()).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        handle.scroll_to_item(scroll_idx);
                                        let id = item_id.clone();
                                        st.update(cx, |s, cx| {
                                            s.store.focused_timeline_item_id = Some(id);
                                            cx.notify();
                                        });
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
                .child({
                    let scroll_col = v_flex()
                        .id("messages-timeline-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .on_scroll(move |_, _, cx| {
                            let cur_max_y = f32::from(scroll_check.max_offset().y);
                            let cur_off_y = f32::from(scroll_check.offset().y);
                            let next_scrolled_up = cur_max_y > 40.0 && (cur_max_y + cur_off_y) > 48.0;
                            st_scroll_sync.update(cx, |s, cx| {
                                let mut changed = s.store.focused_timeline_item_id.take().is_some();
                                if s.store.timeline_scrolled_up != next_scrolled_up {
                                    s.store.timeline_scrolled_up = next_scrolled_up;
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
                        .children(items.into_iter().map(|item| {
                            div()
                                .flex_shrink_0()
                                .w_full()
                                .max_w(px(CHAT_MAX_WIDTH))
                                .mx_auto()
                                .child(render_timeline_item(
                                    app_state,
                                    composer_input,
                                    item,
                                    awaiting_action,
                                    project_root.as_deref(),
                                    &highlighter,
                                    palette,
                                    locale,
                                ))
                        }));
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
                // Codex-inspired top-right floating Summary Card / Compact Pill
                .when_some(summary_overlay, |wrap, overlay| {
                    wrap.child(div().absolute().top_3().right_5().child(overlay))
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
                // Floating compact Scroll-to-Bottom button docked right so it never obscures centered text
                .when(show_scroll_bottom, |wrap| {
                    wrap.child(
                        div()
                            .absolute()
                            .bottom_3()
                            .right_5()
                            .child(motion::animate_popover(
                                h_flex()
                                    .id("tl-scroll-bottom")
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .px_3()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_full()
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(palette.border)
                                    .shadow_md()
                                    .hover(|s| {
                                        s.bg(palette.bg_row_hover)
                                            .border_color(palette.border_focus.opacity(0.6))
                                    })
                                    .on_click(move |_, _, cx| {
                                        jump_handle.scroll_to_bottom();
                                        st_jump.update(cx, |s, cx| {
                                            s.store.timeline_scrolled_up = false;
                                            cx.notify();
                                        });
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        Icon::new(LucideIcon::ArrowDown)
                                            .size(palette.icon(13.0))
                                            .text_color(palette.text_primary),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(t(locale, UiText::ScrollToBottom)),
                                    )
                                    .test_support(),
                                "anim-tl-scroll-bottom",
                            )),
                    )
                }),
        )
}

/// Calm centered Welcome Hero sitting directly above the empty-thread Composer:
/// Official unredrawn Cat-Q mark + welcoming title + quiet folder/project picker.
pub fn render_empty_hero_header(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let project_subtitle = store
        .active_workdir()
        .as_deref()
        .map(crate::infra::git::shorten_display_path)
        .unwrap_or_else(|| tr(locale, "Choose a project to start", "先选择一个项目").to_string());
    let logo_path = crate::ui::rail::brand_logo_path();

    motion::animate_message_enter(
        v_flex()
            .w_full()
            .items_center()
            .pb_5()
            .gap_2p5()
            .child(
                gpui_kit::img(logo_path)
                    .size(px(50.0))
                    .rounded_xl(),
            )
            .child(
                div()
                    .text_size(palette.fonts.hero)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(t(locale, UiText::HeroWelcomeTitle)),
            )
            .child(
                h_flex()
                    .id("hero-start-without-project")
                    .px_2p5()
                    .py_0p5()
                    .items_center()
                    .child(
                        div()
                            .max_w(px(420.0))
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(project_subtitle),
                    )
                    .test_support(),
            ),
        "anim-empty-hero",
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EmptyThreadStep {
    OpenProject,
    ConnectModel,
    SetUpAgent,
    Start,
}

fn empty_thread_step(store: &crate::state::DesktopStore) -> EmptyThreadStep {
    if store.active_project().is_none() || store.active_workdir().is_none() {
        return EmptyThreadStep::OpenProject;
    }
    if store.dev_mock_mode || DesktopConfig::dev_mock_enabled() {
        return EmptyThreadStep::Start;
    }
    let backend = store.active_agent_backend;
    if backend != AgentBackend::Native {
        // A successful handshake can still use the agent's default model even when
        // the agent does not expose a list of model choices.
        return if store.acp_config_options.contains_key(&backend)
            && !store.acp_probe_errors.contains_key(&backend)
        {
            EmptyThreadStep::Start
        } else {
            EmptyThreadStep::SetUpAgent
        };
    }

    let model = store.active_thread().map_or(
        store.config.default_model_id.as_str(),
        |thread| thread.model_id.as_str(),
    );
    let (direct_provider, _) = store.resolve_native_provider_and_model(model);
    // These are actual direct credentials, not the availability of the background daemon.
    let direct_key_names: &[&str] = match direct_provider.as_deref() {
        Some("anthropic") => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
        Some("openai") => &["OPENAI_API_KEY"],
        Some("openrouter") => &["OPENROUTER_API_KEY"],
        Some("deepseek") => &["DEEPSEEK_API_KEY"],
        Some("gemini") => &["GEMINI_API_KEY"],
        Some("zhipu") => &["ZHIPU_API_KEY"],
        Some("minimax") => &["MINIMAX_API_KEY"],
        Some("moonshot") => &["MOONSHOT_API_KEY"],
        // Native leaves the untouched default unspecified when no Gateway matches.
        // A direct Anthropic key can still serve this default without qioqiod.
        None if model == "claude-sonnet-4-5" => {
            &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
        }
        _ => &[],
    };
    let direct_ready = direct_key_names.iter().any(|key| {
        store
            .live_turn_env_overrides
            .iter()
            .find(|(name, _)| name == *key)
            .map_or_else(
                || std::env::var(key).is_ok_and(|value| !value.trim().is_empty()),
                |(_, value)| !value.trim().is_empty(),
            )
    });
    let gateway_model_ready = store.http_client.gateway_config().is_some()
        && store.live_providers_error.is_none()
        && (store.has_gateway_pool_model(model)
            || !store.resolve_native_harness_route(model).extra_env.is_empty());
    if direct_ready || gateway_model_ready {
        EmptyThreadStep::Start
    } else {
        EmptyThreadStep::ConnectModel
    }
}

/// One primary next step on an empty thread; secondary tools stay quiet.
pub fn render_empty_quick_actions(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let step = empty_thread_step(store);
    let (icon, label) = match step {
        EmptyThreadStep::OpenProject => (
            LucideIcon::FolderOpen,
            tr(locale, "Open project", "打开项目"),
        ),
        EmptyThreadStep::ConnectModel => (
            LucideIcon::Cpu,
            tr(locale, "Connect a model", "连接模型"),
        ),
        EmptyThreadStep::SetUpAgent => (
            LucideIcon::SquareTerminal,
            tr(locale, "Set up this Agent", "设置当前 Agent"),
        ),
        EmptyThreadStep::Start => (
            LucideIcon::Folder,
            t(locale, UiText::HeroStarterExplainRepo),
        ),
    };
    let primary_state = app_state.clone();
    let secondary_state = app_state.clone();
    let dev_mock = store.dev_mock_mode || DesktopConfig::dev_mock_enabled();

    let quick_chips = [
        (tr(locale, "Streaming", "流式输出"), PresetId::ActiveStreamingTurn),
        (tr(locale, "Tool Storm", "并发工具"), PresetId::ToolExecutionStorm),
        (tr(locale, "Approval", "审批拦截"), PresetId::PendingHighRiskApproval),
        (tr(locale, "Plan", "方案评审"), PresetId::PlanModeReview),
        (tr(locale, "Multi-Diff", "多文件变更"), PresetId::MultiFileDiffAndCheckpoints),
    ];

    v_flex()
        .w_full()
        .max_w(px(CHAT_MAX_WIDTH))
        .mx_auto()
        .items_center()
        .pt_4()
        .gap_3()
        .child(
            h_flex()
                .flex_wrap()
                .justify_center()
                .items_center()
                .gap_3()
                .child(
                    action_button(
                        "empty-starter-0",
                        label,
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(icon))
                    .on_click(move |_, _, cx| {
                        if step == EmptyThreadStep::OpenProject {
                            crate::ui::command_palette::prompt_open_local_folder(
                                &primary_state,
                                locale,
                                cx,
                            );
                            return;
                        }
                        primary_state.update(cx, |s, cx| match step {
                            EmptyThreadStep::OpenProject => unreachable!(),
                            EmptyThreadStep::ConnectModel => {
                                s.store.resources_tab = ResourcesTab::Providers;
                                s.store.navigate_to_mode(PrimaryMode::Resources, 0.0, false);
                                s.scan_local_credentials(cx);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_providers(cx);
                                }
                                cx.notify();
                            }
                            EmptyThreadStep::SetUpAgent => {
                                s.store.integrations_tab = crate::state::IntegrationsTab::Agents;
                                s.store.navigate_to_mode(PrimaryMode::Integrations, 0.0, false);
                                cx.notify();
                            }
                            EmptyThreadStep::Start => s.submit_prompt_and_stream(
                                tr(
                                    locale,
                                    "Summarize the architecture, main modules, and test commands of this repository.",
                                    "梳理此仓库的架构、主要模块和测试命令。",
                                ).to_owned(),
                                cx,
                            ),
                        });
                    }),
                )
                .when(step == EmptyThreadStep::Start, |row| {
                    row.child(
                        action_button(
                            "empty-starter-diff",
                            t(locale, UiText::HeroStarterReviewDiff),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::GitBranch))
                        .on_click(move |_, _, cx| {
                            secondary_state.update(cx, |s, cx| {
                                s.store.right_dock_open = true;
                                s.store.right_dock_tab = RightDockTab::Diff;
                                s.refresh_live_git_diff(cx);
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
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
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_item(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    item: TimelineItem,
    awaiting_action: bool,
    project_root: Option<&str>,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let item_id = match &item {
        TimelineItem::UserMessage { id, .. }
        | TimelineItem::SessionHandoff { id, .. }
        | TimelineItem::AssistantTurn { id, .. }
        | TimelineItem::CheckpointMarker { id, .. }
        | TimelineItem::ApprovalCard { id, .. }
        | TimelineItem::AskUserCard { id, .. }
        | TimelineItem::ProposedPlanCard { id, .. }
        | TimelineItem::ContextCompaction { id, .. }
        | TimelineItem::ErrorBanner { id, .. } => id.clone(),
    };
    let el: AnyElement = match item {
        TimelineItem::UserMessage {
            id,
            text,
            chips,
            timestamp,
        } => render_user_message(
            app_state,
            composer_input,
            &id,
            &text,
            &chips,
            project_root,
            &timestamp,
            palette,
            locale,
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
        } => render_assistant_turn(
            app_state,
            &id,
            &model_id,
            agent_backend,
            thinking,
            work_log,
            work_log_collapsed,
            &markdown,
            segments,
            project_root,
            is_streaming,
            awaiting_action,
            duration_ms,
            tokens_in,
            tokens_out,
            cached_tokens,
            cost_usd,
            highlighter,
            palette,
            locale,
        )
        .into_any_element(),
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
        } => render_approval_card(
            app_state, &id, tier, &tool_name, &target, &preview, &reason, resolution, palette,
            locale,
        )
        .into_any_element(),
        TimelineItem::AskUserCard {
            id,
            question,
            options,
            selected_ids,
            submitted,
            ..
        } => render_ask_user_card(
            app_state,
            &id,
            &question,
            &options,
            &selected_ids,
            submitted,
            palette,
            locale,
        )
        .into_any_element(),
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
            highlighter,
            palette,
            locale,
        )
        .into_any_element(),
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
}
