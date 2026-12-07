use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::{
    CodeBlock as BaseCodeBlock, TableData, TextView as BaseTextView,
    TextViewStyle as BaseTextViewStyle,
};
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AlignItems, AnyElement, App, Bounds, ClipboardItem, DefiniteLength, Display, Element,
    ElementId, Entity, FlexDirection, GlobalElementId, HighlightStyle, Hsla, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, Length, Overflow, ParentElement as _, Pixels,
    ScrollHandle, ShapedLine, SharedString, Size, StatefulInteractiveElement as _, Style,
    StyleRefinement, Styled as _, TextAlign, Window, div, point, px, relative,
};

use crate::domain::*;
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::config::DesktopConfig;
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::infra::service::AgentBackend;
use crate::infra::syntax::{SyntaxHighlighter, wrap_in_markdown_fence};
use crate::state::{AppState, PrimaryMode, ResourcesTab, SettingsTab};
use crate::theme::{CodeThemeId, CodeThemePalette, T3Palette};
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
use crate::ui::controls::{ControlSize, ControlTone, action_button};
use crate::ui::motion;

/// Official T3 Code `--chat-content-max-width: 46rem` (736px).
const CHAT_MAX_WIDTH: f32 = 736.0;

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
    scroll_handle: &ScrollHandle,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let items: Vec<TimelineItem> = store.active_timeline().to_vec();
    let highlighter = store.highlighter.clone();
    let focused_id = store.focused_timeline_item_id.clone();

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
                .child(
                    v_flex()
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
                        .pl(if total_dots >= 2 { px(12.0) } else { px(24.0) })
                        .pr_8()
                        .pt_6()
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
                                    &highlighter,
                                    palette,
                                    locale,
                                ))
                        })),
                )
                .vertical_scrollbar(scroll_handle)
                // Soft bottom transition edge above composer
                .child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .bg(palette.border_subtle.opacity(0.65)),
                )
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
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let has_project = store.active_project().is_some();
    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "qioqio-harness".to_string());
    let st_proj = app_state.clone();
    let logo_path = crate::ui::rail::brand_logo_path();

    motion::animate_message_enter(
        v_flex()
            .w_full()
            .items_center()
            .pb_6()
            .gap_3()
            .child(
                gpui_kit::img(logo_path)
                    .size(px(52.0))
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
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        st_proj.update(cx, |s, cx| {
                            if has_project {
                                s.store.command_palette_open = true;
                            } else {
                                s.store.onboarding_open = true;
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(LucideIcon::Folder)
                            .size(palette.icon(14.5))
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .text_color(palette.text_muted)
                            .child(project_name),
                    )
                    .child(
                        Icon::new(LucideIcon::ChevronDown)
                            .size(palette.icon(12.5))
                            .text_color(palette.text_muted),
                    )
                    .test_support(),
            ),
        "anim-empty-hero",
    )
}

/// Capsule-free horizontal quick actions rendered cleanly BELOW the empty-thread Composer.
/// Strictly `[15px icon + crisp label]` with zero background fill, border, or rounded pill chrome.
pub fn render_empty_quick_actions(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let has_project = store.active_project().is_some();
    let env_blocking = store
        .env_check_report
        .as_ref()
        .map_or(0, crate::infra::env_check::EnvCheckReport::blocking_count);
    let dev_mock = store.dev_mock_mode || DesktopConfig::dev_mock_enabled();

    let mut real_starters: Vec<(LucideIcon, String, &'static str, bool)> = Vec::new();
    if env_blocking > 0 {
        real_starters.push((
            LucideIcon::TriangleAlert,
            match locale {
                Locale::EnUs => format!("Fix {env_blocking} setup issue(s)"),
                Locale::ZhCn => format!("修复 {env_blocking} 项环境阻断问题"),
            },
            "__OPEN_ENV_CHECK__",
            true,
        ));
    } else {
        real_starters.push((
            LucideIcon::Terminal,
            t(locale, UiText::HeroStarterEnvCheck).to_owned(),
            "__OPEN_ENV_CHECK__",
            false,
        ));
    }
    if has_project {
        real_starters.push((
            LucideIcon::Folder,
            t(locale, UiText::HeroStarterExplainRepo).to_owned(),
            "Summarize this repository's architecture, main modules, and build/test commands.",
            false,
        ));
        real_starters.push((
            LucideIcon::Code,
            t(locale, UiText::HeroStarterRunTests).to_owned(),
            "Run the workspace test suite and summarize any failures or warnings.",
            false,
        ));
        real_starters.push((
            LucideIcon::GitBranch,
            t(locale, UiText::HeroStarterReviewDiff).to_owned(),
            "__OPEN_DIFF__",
            false,
        ));
    } else {
        real_starters.push((
            LucideIcon::FolderOpen,
            t(locale, UiText::HeroStarterOpenProject).to_owned(),
            "__OPEN_PALETTE__",
            false,
        ));
        real_starters.push((
            LucideIcon::Activity,
            t(locale, UiText::ProvidersStartDaemon).to_owned(),
            "__START_DAEMON__",
            false,
        ));
    }

    let quick_chips = [
        (tr(locale, "Streaming", "流式输出"), PresetId::ActiveStreamingTurn),
        (tr(locale, "Tool Storm", "并发工具"), PresetId::ToolExecutionStorm),
        (tr(locale, "Approval", "审批拦截"), PresetId::PendingHighRiskApproval),
        (tr(locale, "Plan", "方案评审"), PresetId::PlanModeReview),
        (tr(locale, "Multi-Diff", "多文件变更"), PresetId::MultiFileDiffAndCheckpoints),
    ];

    v_flex()
        .w_full()
        .max_w(px(760.0))
        .mx_auto()
        .items_center()
        .pt_4()
        .gap_3()
        .child(
            h_flex()
                .flex_wrap()
                .justify_center()
                .gap_6()
                .children(
                    real_starters
                        .into_iter()
                        .enumerate()
                        .map(|(idx, (icon, label, action, urgent))| {
                            let st = app_state.clone();
                            let base_fg = if urgent {
                                palette.danger
                            } else {
                                palette.text_secondary
                            };
                            let hover_fg = if urgent {
                                palette.danger
                            } else {
                                palette.accent
                            };
                            h_flex()
                                .id(ElementId::Name(format!("empty-starter-{idx}").into()))
                                .cursor_pointer()
                                .py_1()
                                .gap_1p5()
                                .items_center()
                                .text_size(palette.fonts.xs)
                                .text_color(base_fg)
                                .hover(move |s| s.text_color(hover_fg))
                                .on_click(move |_, _, cx| {
                                    st.update(cx, |s, cx| match action {
                                        "__OPEN_ENV_CHECK__" => {
                                            s.store.primary_mode =
                                                crate::state::PrimaryMode::Settings;
                                            s.store.settings_tab =
                                                crate::state::SettingsTab::Environment;
                                            s.refresh_env_self_check(cx);
                                            cx.notify();
                                        }
                                        "__OPEN_DIFF__" => {
                                            s.store.right_dock_open = true;
                                            s.store.right_dock_tab = RightDockTab::Diff;
                                            s.refresh_live_git_diff(cx);
                                            cx.notify();
                                        }
                                        "__OPEN_PALETTE__" => {
                                            s.store.command_palette_open = true;
                                            cx.notify();
                                        }
                                        "__START_DAEMON__" => {
                                            s.start_or_connect_qioqiod(cx);
                                        }
                                        prompt => {
                                            s.submit_prompt_and_stream(prompt.to_owned(), cx);
                                        }
                                    });
                                })
                                .child(
                                    Icon::new(icon)
                                        .size(palette.icon(15.0))
                                        .text_color(base_fg),
                                )
                                .child(label)
                                .test_support()
                        }),
                ),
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

fn render_timeline_item(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    item: TimelineItem,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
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
            is_streaming,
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
fn render_user_message(
    app_state: &Entity<AppState>,
    _composer_input: &Entity<TextareaState>,
    id: &str,
    text: &str,
    chips: &[ContextChip],
    timestamp: &str,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let copy_user = text.to_string();
    let copy_btn_text = text.to_string();
    let revert_msg_id = id.to_string();
    let st_copy = app_state.clone();
    let st_copy_btn = app_state.clone();
    let st_revert = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("usr-{id}").into()))
        .w_full()
        .items_end()
        .gap_1()
        .child(
            v_flex()
                .id(ElementId::Name(format!("usr-bubble-{id}").into()))
                .max_w(px(620.0))
                .px_4()
                .py_3()
                .gap_2()
                .rounded_2xl()
                .bg(palette.bg_message_user)
                .border_1()
                .border_color(palette.border_subtle.opacity(0.75))
                .when(!chips.is_empty(), |this| {
                    this.child(h_flex().flex_wrap().gap_1p5().children(chips.iter().map(|chip| {
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py(px(2.0))
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                Icon::new(match chip.kind {
                                    ContextChipKind::Skill => LucideIcon::Sparkles,
                                    ContextChipKind::PullRequest => LucideIcon::GitPullRequest,
                                    _ => LucideIcon::FileText,
                                })
                                .size(palette.icon(11.0))
                                .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(11.5))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.accent)
                                    .child(chip.label.clone()),
                            )
                            .when(!chip.detail.is_empty(), |r| {
                                r.child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(chip.detail.clone()),
                                )
                            })
                    })))
                })
                .child(
                    TextView::markdown(
                        ElementId::Name(format!("usr-sel-{id}").into()),
                        text.to_string(),
                    )
                    .selectable(true)
                    .style(markdown_text_view_style(palette))
                    .inline_code_style(markdown_inline_code_refinement(palette))
                    .blockquote_style(markdown_blockquote_refinement(palette))
                    .line_height(gpui_kit::relative(1.65))
                    .text_size(palette.fonts.body)
                    .text_color(palette.text_primary),
                )
                .context_menu(move |menu, _, _| {
                    let msg = copy_user.clone();
                    let st = st_copy.clone();
                    menu.item(
                        PopupMenuItem::new(tr(locale, "Copy message", "复制消息"))
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(msg.clone()));
                                st.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "Copied message", "已复制消息"),
                                        None,
                                    );
                                    cx.notify();
                                });
                            }),
                    )
                }),
        )
        // Right-aligned user action bar: `[time] [Copy] [Revert]`
        .child(
            h_flex()
                .pr_1()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(timestamp.to_string()),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("usr-copy-btn-{id}").into()))
                        .cursor_pointer()
                        .size(px(24.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(tr(locale, "Copy prompt", "复制提示词")).build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_btn_text.clone()));
                            st_copy_btn.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied message", "已复制消息"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(palette.icon(13.5))
                                .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("usr-revert-btn-{id}").into()))
                        .cursor_pointer()
                        .size(px(24.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(|window, cx| {
                            Tooltip::new("Undo to this point").build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let mid = revert_msg_id.clone();
                            st_revert.update(cx, |s, cx| {
                                s.store.request_undo_to_user_message(&mid);
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Undo2)
                                .size(palette.icon(13.5))
                                .text_color(palette.text_muted),
                        )
                        .test_support(),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_session_handoff_card(
    app_state: &Entity<AppState>,
    id: &str,
    from_backend: AgentBackend,
    to_backend: AgentBackend,
    source_title: &str,
    message_count: usize,
    turn_count: usize,
    payload: &str,
    status: HandoffStatus,
    timestamp: &str,
    expanded: bool,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let toggle_id = id.to_owned();
    let copy_payload = payload.to_owned();
    let st_toggle = app_state.clone();
    let st_copy = app_state.clone();

    let (status_fg, status_bg, stripe_color) = match status {
        HandoffStatus::Pending => (
            palette.status_running,
            palette.accent_soft,
            palette.status_running,
        ),
        HandoffStatus::Delivered => (palette.success, palette.success_soft, palette.accent),
        HandoffStatus::Failed => (palette.danger, palette.danger_soft, palette.danger),
    };

    let meta_summary = match locale {
        Locale::ZhCn => {
            if expanded {
                format!("{source_title} · 已压缩 {message_count} 条消息 / {turn_count} 轮上下文")
            } else {
                format!(
                    "{source_title} · 已折叠内部交接摘要（{message_count} 条消息 / {turn_count} 轮）"
                )
            }
        }
        Locale::EnUs => {
            if expanded {
                format!("{source_title} · {message_count} messages / {turn_count} turns compressed")
            } else {
                format!(
                    "{source_title} · Compressed handoff context collapsed ({message_count} msgs / {turn_count} turns)"
                )
            }
        }
    };

    h_flex()
        .id(ElementId::Name(format!("handoff-card-{id}").into()))
        .w_full()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(div().w(px(3.0)).flex_shrink_0().bg(stripe_color))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("handoff-toggle-{id}").into()))
                        .cursor_pointer()
                        .px_3p5()
                        .py_2p5()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.65)))
                        .on_click(move |_, _, cx| {
                            let tid = toggle_id.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_handoff_expanded(&tid);
                                cx.notify();
                            });
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(LucideIcon::ArrowRightLeft)
                                                        .size(palette.icon(13.5))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(tr(
                                                            locale,
                                                            "Session Handoff",
                                                            "会话交接",
                                                        )),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py(px(2.0))
                                                .rounded_md()
                                                .bg(palette.bg_canvas)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(render_agent_runtime_icon(
                                                    from_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_secondary)
                                                        .child(from_backend.display_name()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child("→"),
                                                )
                                                .child(render_agent_runtime_icon(
                                                    to_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(to_backend.display_name()),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(meta_summary),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("handoff-status-{id}").into(),
                                        ))
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded_md()
                                        .bg(status_bg)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(status_fg)
                                        .child(status.label_for(locale))
                                        .test_support(),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(timestamp.to_owned()),
                                )
                                .child(
                                    Icon::new(if expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(palette.icon(13.0))
                                    .text_color(palette.text_muted),
                                ),
                        )
                        .test_support(),
                )
                .when(expanded, |col| {
                    col.child(motion::animate_expand_reveal(
                        v_flex()
                            .id(ElementId::Name(format!("handoff-body-{id}").into()))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_code)
                            .px_3p5()
                            .py_3()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Internal Compressed Summary & Instructions",
                                                "内部压缩摘要与交接指令",
                                            )),
                                    )
                                    .child(
                                        action_button(
                                            ElementId::Name(
                                                format!("handoff-copy-{id}").into(),
                                            ),
                                            t(locale, UiText::ActionCopy),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Copy))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_payload.clone(),
                                            ));
                                            st_copy.update(cx, |s, cx| {
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(
                                                        locale,
                                                        "Copied handoff context",
                                                        "已复制交接上下文",
                                                    ),
                                                    None,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    ),
                            )
                            .child(
                                TextView::markdown(
                                    ElementId::Name(format!("handoff-md-{id}").into()),
                                    payload.to_owned(),
                                )
                                .selectable(true)
                                .style(markdown_text_view_style(palette))
                                .inline_code_style(markdown_inline_code_refinement(palette))
                                .blockquote_style(markdown_blockquote_refinement(palette))
                                .line_height(gpui_kit::relative(1.6))
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary),
                            )
                            .test_support(),
                        ElementId::Name(format!("anim-handoff-body-{id}").into()),
                    ))
                }),
        )
        .test_support()
}

#[allow(clippy::too_many_arguments)]
fn render_assistant_turn(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
    agent_backend: Option<AgentBackend>,
    thinking: Option<ThinkingBlock>,
    work_log: Vec<WorkLogEntry>,
    work_log_collapsed: bool,
    markdown: &str,
    is_streaming: bool,
    duration_ms: u64,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let turn_id_thinking = id.to_string();
    let turn_id_wl = id.to_string();
    let st_think = app_state.clone();
    let st_wl = app_state.clone();
    let copy_text = markdown.to_string();
    let ctx_copy_text = markdown.to_string();
    let ctx_turn_id = id.to_string();
    let ctx_has_work_log = !work_log.is_empty();
    let st_ctx = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("asst-{id}").into()))
        .w_full()
        .gap_3()
        .context_menu(move |menu, _, _| {
            let md = ctx_copy_text.clone();
            let st_cp = st_ctx.clone();
            let st_tog = st_ctx.clone();
            let tid = ctx_turn_id.clone();
            let mut m = menu.item(
                PopupMenuItem::new(tr(locale, "Copy response (Markdown)", "复制回复 (Markdown)"))
                    .icon(Icon::new(LucideIcon::Copy))
                    .disabled(md.trim().is_empty())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied response", "已复制回复"),
                                None,
                            );
                            cx.notify();
                        });
                    }),
            );
            if ctx_has_work_log {
                m = m.item(
                    PopupMenuItem::new(tr(locale, "Toggle work log", "展开/收起执行记录"))
                        .icon(Icon::new(LucideIcon::Terminal))
                        .on_click(move |_, _, cx| {
                            let id = tid.clone();
                            st_tog.update(cx, |s, cx| {
                                s.store.toggle_work_log_collapsed(&id);
                                cx.notify();
                            });
                        }),
                );
            }
            m
        })
        // Clean T3 Code Thinking / Working row (Image 6)
        .when_some(thinking, |this, tb| {
            this.child(
                v_flex()
                    .gap_1p5()
                    .when(tb.is_active, |col| {
                        col.child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => format!(
                                        "Working for {:.0}s",
                                        tb.duration_ms as f64 / 1000.0
                                    ),
                                    Locale::ZhCn => format!(
                                        "正在处理 {:.0}s",
                                        tb.duration_ms as f64 / 1000.0
                                    ),
                                }),
                        )
                        .child(div().h(px(1.0)).w_full().bg(palette.border_subtle))
                    })
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("think-hdr-{id}").into()))
                            .cursor_pointer()
                            .items_center()
                            .gap_1p5()
                            .on_click(move |_, _, cx| {
                                let tid = turn_id_thinking.clone();
                                st_think.update(cx, |s, cx| {
                                    s.store.toggle_thinking_expanded(&tid);
                                    cx.notify();
                                });
                            })
                            .child(if tb.is_active {
                                motion::animate_pulse(
                                    Icon::new(LucideIcon::Brain)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.accent),
                                    ElementId::Name(format!("anim-think-{id}").into()),
                                    0.4,
                                    1300,
                                )
                                .into_any_element()
                            } else {
                                Icon::new(if tb.expanded {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(palette.icon(13.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                            })
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(if tb.is_active {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(if tb.is_active {
                                        if locale == Locale::ZhCn {
                                            "思考中".to_string()
                                        } else {
                                            "Thinking".to_string()
                                        }
                                    } else if locale == Locale::ZhCn {
                                        format!("已思考 {:.1}s", tb.duration_ms as f64 / 1000.0)
                                    } else {
                                        format!(
                                            "Thought for {:.1}s",
                                            tb.duration_ms as f64 / 1000.0
                                        )
                                    }),
                            ),
                    )
                    .when(tb.expanded, |box_el| {
                        box_el.child(motion::animate_expand_reveal(
                            div()
                                .pl_4()
                                .border_l_2()
                                .border_color(palette.border)
                                .child(
                                    TextView::markdown(
                                        ElementId::Name(format!("think-sel-{id}").into()),
                                        tb.text,
                                    )
                                    .selectable(true)
                                    .style(markdown_text_view_style(palette))
                                    .inline_code_style(markdown_inline_code_refinement(palette))
                                    .blockquote_style(markdown_blockquote_refinement(palette))
                                    .line_height(gpui_kit::relative(1.6))
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted),
                                ),
                            ElementId::Name(format!("anim-think-body-{id}").into()),
                        ))
                    }),
            )
        })
        // Grouped WorkLog accordion ("Worked for Xs · N steps")
        .when(!work_log.is_empty(), |this| {
            let total_ms: u64 = work_log.iter().map(|w| w.duration_ms).sum();
            let running = work_log
                .iter()
                .filter(|w| w.status == ToolStatus::Running)
                .count();
            let step_count = work_log.len();
            this.child(
                v_flex()
                    .rounded_xl()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wl-hdr-{id}").into()))
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .on_click(move |_, _, cx| {
                                let tid = turn_id_wl.clone();
                                st_wl.update(cx, |s, cx| {
                                    s.store.toggle_work_log_collapsed(&tid);
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(if work_log_collapsed {
                                            LucideIcon::ChevronRight
                                        } else {
                                            LucideIcon::ChevronDown
                                        })
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(if running > 0 {
                                                match locale {
                                                    Locale::EnUs => format!(
                                                        "Working ({running} active · {step_count} steps)"
                                                    ),
                                                    Locale::ZhCn => format!(
                                                        "执行中（{running} 项进行中 · 共 {step_count} 步）"
                                                    ),
                                                }
                                            } else {
                                                match locale {
                                                    Locale::EnUs => format!(
                                                        "Worked for {:.1}s · {step_count} steps",
                                                        total_ms as f64 / 1000.0
                                                    ),
                                                    Locale::ZhCn => format!(
                                                        "已执行 {:.1}s · {step_count} 步",
                                                        total_ms as f64 / 1000.0
                                                    ),
                                                }
                                            }),
                                    ),
                            ),
                    )
                    .when(!work_log_collapsed, |box_el| {
                        box_el.child(motion::animate_expand_reveal(
                            v_flex()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .children(work_log.into_iter().map(|entry| {
                                    render_work_log_row(app_state, id, entry, palette, locale)
                                })),
                            ElementId::Name(format!("anim-wl-body-{id}").into()),
                        ))
                    }),
            )
        })
        // Hybrid Markdown Body: selectable `TextView::markdown` (prose + GFM tables) + selectable Tree-sitter CodeBlocks
        .child(
            v_flex()
                .gap_3p5()
                .when(!markdown.trim().is_empty(), |col| {
                    let segments = split_markdown_preserving_tables(markdown);
                    let st_tbl = app_state.clone();
                    col.children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
                        MarkdownSegment::Prose(chunk) => div()
                            .w_full()
                            .min_w_0()
                            .child(
                                render_selectable_markdown_chunk(
                                    &st_tbl,
                                    &format!("asst-md-{id}-{idx}"),
                                    chunk,
                                    palette.fonts.body,
                                    palette.text_primary,
                                    gpui_kit::relative(1.65),
                                    palette,
                                    locale,
                                ),
                            )
                            .into_any_element(),
                        MarkdownSegment::CodeBlock { language, code } => {
                            render_treesitter_code_card(
                                app_state,
                                &format!("{id}-{idx}"),
                                &language,
                                &code,
                                highlighter,
                                palette,
                                locale,
                            )
                        }
                        MarkdownSegment::Table { .. } => div().into_any_element(),
                    }))
                })
                .when(is_streaming, |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(motion::animate_pulse(
                                div().w(px(6.0)).h(px(14.0)).rounded_xs().bg(palette.accent),
                                ElementId::Name(format!("anim-stream-cur-{id}").into()),
                                0.2,
                                900,
                            ))
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        "输出中…"
                                    } else {
                                        "Streaming..."
                                    }),
                            ),
                    )
                }),
        )
        // Minimalist Assistant Action Bar (Left: `[Copy] [Fork] · elapsed`, Right: brand icon + model + hover metrics)
        .child({
            let st_cp = app_state.clone();
            let st_fork = app_state.clone();
            let fork_turn_id = id.to_string();
            let elapsed_label = if duration_ms >= 1000 {
                format!("{:.1}s", duration_ms as f64 / 1000.0)
            } else if is_streaming {
                if locale == Locale::ZhCn {
                    "输出中".to_owned()
                } else {
                    "streaming".to_owned()
                }
            } else if locale == Locale::ZhCn {
                "刚刚".to_owned()
            } else {
                "just now".to_owned()
            };
            let model_clean = model_id.trim();
            let model_display = if model_clean.is_empty() {
                tr(locale, "Default model", "默认模型").to_owned()
            } else {
                model_clean.to_owned()
            };
            let has_tokens = tokens_in > 0 || tokens_out > 0;
            let token_tooltip = match locale {
                Locale::EnUs => format!(
                    "{tokens_in} in · {tokens_out} out ({cached_tokens} cached) · ${cost_usd:.4}"
                ),
                Locale::ZhCn => format!(
                    "输入 {tokens_in} · 输出 {tokens_out}（缓存 {cached_tokens}）· ${cost_usd:.4}"
                ),
            };
            h_flex()
                .pt_0p5()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("copy-turn-{id}").into()))
                                .cursor_pointer()
                                .size(px(26.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(t(locale, UiText::ActionCopy)).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    st_cp.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied response", "已复制回复"),
                                            None,
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("fork-turn-{id}").into()))
                                .cursor_pointer()
                                .size(px(26.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(t(locale, UiText::ActionFork)).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    let tid = fork_turn_id.clone();
                                    st_fork.update(cx, |s, cx| {
                                        s.store.fork_thread_at_item(&tid);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::GitFork)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            div()
                                .pl_1()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(elapsed_label),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .when_some(agent_backend, |row, backend| {
                            row.child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(render_agent_runtime_icon(
                                        backend,
                                        palette.icon(12.5),
                                        palette,
                                    ))
                                    .child(backend.display_name()),
                            )
                            .child(div().text_color(palette.text_muted).child("·"))
                        })
                        .child(if model_clean.is_empty() {
                            Icon::new(LucideIcon::Cpu)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                        } else {
                            let brand = BrandIcon::for_provider_or_model(model_clean);
                            render_brand_icon(brand, palette.icon(12.0), palette)
                        })
                        .child(model_display)
                        .when(has_tokens, |row| {
                            row.child(
                                div()
                                    .id(ElementId::Name(format!("turn-tok-{id}").into()))
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(palette.bg_surface)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(token_tooltip.clone()).build(window, cx)
                                    })
                                    .child(format!("{} tok", tokens_in + tokens_out)),
                            )
                        }),
                )
        })
}

fn render_work_log_row(
    app_state: &Entity<AppState>,
    turn_id: &str,
    entry: WorkLogEntry,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let tid = turn_id.to_string();
    let eid = entry.id.clone();
    let st = app_state.clone();
    let st_diff = app_state.clone();

    let status_color = match entry.status {
        ToolStatus::Running => palette.accent,
        ToolStatus::Success => palette.success,
        ToolStatus::Failed => palette.danger,
    };
    let icon = match entry.kind {
        ToolKind::Read => LucideIcon::FileText,
        ToolKind::Search => LucideIcon::Search,
        ToolKind::Edit | ToolKind::Write => LucideIcon::FileCode,
        ToolKind::Bash => LucideIcon::Terminal,
        ToolKind::SubAgent => LucideIcon::Bot,
        ToolKind::Mcp => LucideIcon::Cpu,
    };

    v_flex()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .id(ElementId::Name(format!("wl-row-{turn_id}-{}", entry.id).into()))
                .cursor_pointer()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .hover(|s| s.bg(palette.bg_row_hover))
                .on_click(move |_, _, cx| {
                    let t = tid.clone();
                    let e = eid.clone();
                    st.update(cx, |s, cx| {
                        s.store.toggle_work_log_entry_expanded(&t, &e);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .overflow_hidden()
                        .child(div().size(px(6.0)).rounded_full().bg(status_color))
                        .child(if let Some(sub_agent) = entry.delegated_agent {
                            render_agent_runtime_icon(sub_agent, palette.icon(13.0), palette)
                        } else {
                            Icon::new(icon)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                        })
                        .when_some(entry.delegated_agent, |row, sub_agent| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .text_size(palette.fs(10.0))
                                    .text_color(palette.text_secondary)
                                    .child(match locale {
                                        Locale::ZhCn => format!("委派 · {}", sub_agent.display_name()),
                                        Locale::EnUs => format!("Delegated · {}", sub_agent.display_name()),
                                    }),
                            )
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(entry.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(entry.target.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_shrink_0()
                        .when_some(entry.diff_stats, |this, (add, del)| {
                            this.child(
                                h_flex()
                                    .gap_1()
                                    .text_size(palette.fs(11.0))
                                    .child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{add}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("-{del}")),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(format!("{}ms", entry.duration_ms)),
                        ),
                ),
        )
        .when(entry.expanded, |this| {
            let st_wl_cp = app_state.clone();
            let copy_wl_detail = if entry.detail_output.trim().is_empty() {
                entry.summary.clone()
            } else {
                format!("{}\n\n{}", entry.summary, entry.detail_output)
            };
            this.child(
                v_flex()
                    .px_4()
                    .py_2p5()
                    .gap_2()
                    .bg(palette.bg_code)
                    .child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        BaseTextView::markdown(
                                            ElementId::Name(
                                                format!("wl-sum-{turn_id}-{}", entry.id).into(),
                                            ),
                                            entry.summary.clone(),
                                        )
                                        .selectable(true)
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("wl-copy-{turn_id}-{}", entry.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .gap_1()
                                    .items_center()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_wl_detail.clone(),
                                        ));
                                        st_wl_cp.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied output", "已复制输出"),
                                                None,
                                            );
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Copy)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::ActionCopy)),
                                    ),
                            ),
                    )
                    .when(!entry.detail_output.trim().is_empty(), |box_el| {
                        let out_style = BaseTextViewStyle::default()
                            .with_foreground(palette.text_muted)
                            .with_selection(palette.accent.opacity(0.25))
                            .with_code_background(gpui_kit::transparent_black())
                            .with_border(gpui_kit::transparent_black())
                            .with_paragraph_gap(gpui_kit::rems(0.0))
                            .with_code_block(
                                StyleRefinement::default()
                                    .p_0()
                                    .border_0()
                                    .bg(gpui_kit::transparent_black())
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fs(11.0))
                                    .line_height(gpui_kit::relative(1.5))
                                    .text_color(palette.text_muted),
                            );
                        box_el.child(
                            div()
                                .id(ElementId::Name(
                                    format!("wl-out-scroll-{turn_id}-{}", entry.id).into(),
                                ))
                                .w_full()
                                .min_w_0()
                                .child(
                                    BaseTextView::markdown(
                                        ElementId::Name(
                                            format!("wl-out-{turn_id}-{}", entry.id).into(),
                                        ),
                                        wrap_in_markdown_fence(&entry.detail_output),
                                    )
                                    .selectable(true)
                                    .style(out_style),
                                ),
                        )
                    })
                    .when(entry.diff_stats.is_some(), |inner| {
                        inner.child(
                            h_flex().justify_end().child(
                                action_button(
                                    ElementId::Name(
                                        format!("wl-open-diff-{}", entry.id).into(),
                                    ),
                                    tr(locale, "View in Diff", "查看变更"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Diff))
                                .on_click(move |_, _, cx| {
                                    st_diff.update(cx, |s, cx| {
                                        s.store.right_dock_open = true;
                                        s.store.right_dock_tab = RightDockTab::Diff;
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                    }),
            )
        })
}

fn markdown_text_view_style(palette: &T3Palette) -> TextViewStyle {
    let mut table = StyleRefinement::default().rounded_lg().border_color(palette.border_subtle);
    table.overflow.x = Some(Overflow::Scroll);
    let table_head = StyleRefinement::default()
        .bg(palette.bg_surface)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(palette.text_primary);
    let table_cell = StyleRefinement::default().px_3().py_2();
    let mut style = TextViewStyle::default()
        .paragraph_gap(gpui_kit::rems(0.75))
        .table(table)
        .table_head(table_head)
        .table_cell(table_cell)
        .inline_code(HighlightStyle {
            background_color: Some(palette.bg_code_inline),
            color: Some(palette.text_primary),
            ..Default::default()
        });
    style.heading_base_font_size = palette.fonts.body;
    style.is_dark = palette.is_dark;
    style
}

fn markdown_inline_code_refinement(palette: &T3Palette) -> StyleRefinement {
    StyleRefinement::default()
        .font_family(palette.mono_font_family)
        .bg(palette.bg_code_inline)
        .text_color(palette.text_primary)
        .border_1()
        .border_color(palette.border_subtle)
        .rounded_sm()
}

fn markdown_blockquote_refinement(palette: &T3Palette) -> StyleRefinement {
    StyleRefinement::default()
        .border_l_2()
        .border_color(palette.border_focus)
        .pl_3()
        .text_color(palette.text_secondary)
}

#[allow(clippy::too_many_arguments)]
fn render_selectable_markdown_chunk(
    app_state: &Entity<AppState>,
    id: &str,
    chunk: String,
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    line_height: gpui_kit::DefiniteLength,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let st_tbl = app_state.clone();
    let pal = *palette;
    TextView::markdown(ElementId::Name(id.to_owned().into()), chunk)
        .selectable(true)
        .style(markdown_text_view_style(palette))
        .inline_code_style(markdown_inline_code_refinement(palette))
        .blockquote_style(markdown_blockquote_refinement(palette))
        .line_height(line_height)
        .text_size(font_size)
        .text_color(text_color)
        .table_actions(move |table: &TableData, _, _| {
            let md = table.markdown.clone();
            let st_cp = st_tbl.clone();
            h_flex().w_full().justify_end().child(
                h_flex()
                    .id("copy-table-btn")
                    .cursor_pointer()
                    .h(px(22.0))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .hover(move |s| s.bg(pal.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied table", "已复制表格"),
                                None,
                            );
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(LucideIcon::Copy)
                            .size(pal.icon(11.0))
                            .text_color(pal.text_muted),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(tr(locale, "Copy table", "复制表格")),
                    )
                    .test_support(),
            )
        })
}

type SharedCodeHighlighterFn =
    Arc<dyn Fn(&BaseCodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync>;

fn cached_code_highlighter(theme: CodeThemePalette, language: &str) -> SharedCodeHighlighterFn {
    static CACHE: OnceLock<Mutex<HashMap<(CodeThemeId, String), SharedCodeHighlighterFn>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let lang_key = language.trim().to_ascii_lowercase();
    let mut guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((theme.id, lang_key.clone()))
        .or_insert_with(|| {
            Arc::new(move |block: &BaseCodeBlock| {
                let code = block.code();
                SyntaxHighlighter::new()
                    .highlight_byte_ranges(&lang_key, code.as_ref())
                    .into_iter()
                    .map(|(range, scope)| {
                        (
                            range,
                            HighlightStyle {
                                color: Some(theme.color(scope)),
                                ..Default::default()
                            },
                        )
                    })
                    .collect()
            })
        })
        .clone()
}

struct WrappedGutterPrepaint {
    gutter_bounds: Bounds<Pixels>,
    code_top: Pixels,
    line_height: Pixels,
    visible_numbers: Vec<(Pixels, ShapedLine)>,
}

/// Lays out a non-selectable line-number gutter next to a soft-wrapping
/// `BaseTextView::markdown` code block and paints each logical line number at
/// the top visual row of its corresponding wrapped line.
struct WrappedCodeWithGutter {
    gutter_w: Pixels,
    gap: Pixels,
    code_text: SharedString,
    mono_font_family: SharedString,
    font_size: Pixels,
    line_number_color: Hsla,
    code_el: AnyElement,
}

impl Element for WrappedCodeWithGutter {
    type RequestLayoutState = (LayoutId, LayoutId);
    type PrepaintState = WrappedGutterPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let gutter_layout_id = window.request_layout(
            Style {
                size: Size {
                    width: Length::Definite(DefiniteLength::Absolute(self.gutter_w.into())),
                    height: Length::Auto,
                },
                flex_shrink: 0.0,
                ..Default::default()
            },
            [],
            cx,
        );
        let code_layout_id = self.code_el.request_layout(window, cx);
        let row_layout_id = window.request_layout(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: Some(AlignItems::Stretch),
                size: Size {
                    width: relative(1.0).into(),
                    height: Length::Auto,
                },
                min_size: Size {
                    width: px(0.0).into(),
                    height: Length::Auto,
                },
                gap: Size {
                    width: self.gap.into(),
                    height: px(0.0).into(),
                },
                ..Default::default()
            },
            [gutter_layout_id, code_layout_id],
            cx,
        );
        (row_layout_id, (gutter_layout_id, code_layout_id))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (gutter_layout_id, code_layout_id): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let gutter_bounds = window.layout_bounds(*gutter_layout_id);
        let code_bounds = window.layout_bounds(*code_layout_id);
        self.code_el.prepaint(window, cx);

        let line_height = window
            .pixel_snap(relative(1.65).to_pixels(self.font_size.into(), window.rem_size()));
        let mut ts = window.text_style();
        ts.font_family = self.mono_font_family.clone();
        ts.font_size = self.font_size.into();
        ts.line_height = relative(1.65);
        ts.color = self.line_number_color;

        let clip = window.content_mask().bounds;
        let wrap_width = (code_bounds.size.width > px(1.0)).then_some(code_bounds.size.width);
        let mut visible_numbers = Vec::new();
        let text_system = window.text_system().clone();

        if self.code_text.is_empty() {
            let line_top = code_bounds.top();
            if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                let label: SharedString = "1".into();
                let shaped = text_system.shape_line(
                    label.clone(),
                    self.font_size,
                    &[ts.to_run(label.len())],
                    None,
                );
                visible_numbers.push((px(0.0), shaped));
            }
        } else if let Ok(wrapped_lines) = text_system.shape_text(
            self.code_text.clone(),
            self.font_size,
            &[ts.to_run(self.code_text.len())],
            wrap_width,
            None,
        ) {
            let mut y_offset = px(0.0);
            for (idx, wrapped) in wrapped_lines.into_iter().enumerate() {
                let line_top = code_bounds.top() + y_offset;
                if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                    let label: SharedString = format!("{}", idx + 1).into();
                    let shaped = text_system.shape_line(
                        label.clone(),
                        self.font_size,
                        &[ts.to_run(label.len())],
                        None,
                    );
                    visible_numbers.push((y_offset, shaped));
                }
                y_offset += line_height * (wrapped.wrap_boundaries().len() + 1) as f32;
            }
        } else {
            let mut y_offset = px(0.0);
            for (idx, _) in self.code_text.split('\n').enumerate() {
                let line_top = code_bounds.top() + y_offset;
                if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                    let label: SharedString = format!("{}", idx + 1).into();
                    let shaped = text_system.shape_line(
                        label.clone(),
                        self.font_size,
                        &[ts.to_run(label.len())],
                        None,
                    );
                    visible_numbers.push((y_offset, shaped));
                }
                y_offset += line_height;
            }
        }

        WrappedGutterPrepaint {
            gutter_bounds,
            code_top: code_bounds.top(),
            line_height,
            visible_numbers,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (y_offset, shaped) in &prepaint.visible_numbers {
            _ = shaped.paint(
                point(prepaint.gutter_bounds.left(), prepaint.code_top + *y_offset),
                prepaint.line_height,
                TextAlign::Right,
                Some(prepaint.gutter_bounds.size.width),
                window,
                cx,
            );
        }
        self.code_el.paint(window, cx);
    }
}

/// Renders a selectable monospace code body using decoupled `tm-themes` syntax colors
/// alongside a non-selectable line-number gutter that tracks soft word-wrapping.
pub fn render_selectable_code_body(
    key: &str,
    language: &str,
    code: &str,
    palette: &T3Palette,
) -> AnyElement {
    let ct = palette.code_theme;
    let body = code.strip_suffix('\n').unwrap_or(code);
    let line_count = body.split('\n').count().max(1);
    let gutter_w = if line_count >= 1000 {
        36.0
    } else if line_count >= 100 {
        30.0
    } else {
        26.0
    };

    let code_style = BaseTextViewStyle::default()
        .with_foreground(ct.fg)
        .with_selection(palette.accent.opacity(if ct.is_dark { 0.34 } else { 0.22 }))
        .with_code_background(gpui_kit::transparent_black())
        .with_border(gpui_kit::transparent_black())
        .with_paragraph_gap(gpui_kit::rems(0.0))
        .with_code_block(
            StyleRefinement::default()
                .p_0()
                .border_0()
                .bg(gpui_kit::transparent_black())
                .font_family(palette.mono_font_family)
                .text_size(palette.code_font_size)
                .line_height(gpui_kit::relative(1.65))
                .text_color(ct.fg),
        );
    let hl = cached_code_highlighter(ct, language);

    let code_el = div()
        .id(ElementId::Name(format!("code-sel-wrap-{key}").into()))
        .flex_1()
        .min_w_0()
        .child(
            BaseTextView::markdown(
                ElementId::Name(format!("code-sel-{key}").into()),
                wrap_in_markdown_fence(body),
            )
            .selectable(true)
            .style(code_style)
            .shared_code_block_highlighter(hl),
        )
        .test_support()
        .into_any_element();

    WrappedCodeWithGutter {
        gutter_w: px(gutter_w),
        gap: px(12.0),
        code_text: SharedString::from(body.to_owned()),
        mono_font_family: SharedString::from(palette.mono_font_family),
        font_size: palette.code_font_size,
        line_number_color: ct.line_number,
        code_el,
    }
    .into_any_element()
}

pub fn render_treesitter_code_card(
    app_state: &Entity<AppState>,
    key: &str,
    language: &str,
    code: &str,
    _highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> AnyElement {
    let copy_code = code.to_owned();
    let st_cp = app_state.clone();
    let lang_label = if language.trim().is_empty() {
        "text".to_owned()
    } else {
        language.to_owned()
    };
    let ct = palette.code_theme;

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .when(!palette.is_dark, gpui_kit::Styled::shadow_xs)
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(32.0))
                .px_3p5()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Code)
                                .size(palette.icon(12.0))
                                .text_color(ct.line_number),
                        )
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(ct.line_number)
                                .child(lang_label),
                        ),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("copy-code-{key}").into()))
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(ct.fg.opacity(0.08)))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_code.clone()));
                            st_cp.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied code", "已复制代码"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(palette.icon(11.5))
                                .text_color(ct.line_number),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(ct.line_number)
                                .child(t(locale, UiText::ActionCopy)),
                        )
                        .test_support(),
                ),
        )
        .child(
            v_flex()
                .id(ElementId::Name(format!("code-scroll-{key}").into()))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(render_selectable_code_body(key, language, code, palette))
                .test_support(),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_checkpoint_marker(
    app_state: &Entity<AppState>,
    id: &str,
    turn_index: usize,
    git_ref: &str,
    files_changed: usize,
    added: usize,
    removed: usize,
    summary: &str,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let st_diff = app_state.clone();
    let st_restore = app_state.clone();
    let git_ref_owned = git_ref.to_string();

    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .py_1()
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded_full()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(match locale {
                            Locale::EnUs => format!("Checkpoint #{turn_index}"),
                            Locale::ZhCn => format!("检查点 #{turn_index}"),
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .child(match locale {
                            Locale::EnUs => format!("{files_changed} files · {summary}"),
                            Locale::ZhCn => format!("{files_changed} 个文件 · {summary}"),
                        }),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .text_size(palette.fs(11.0))
                        .child(
                            div()
                                .text_color(palette.diff_add_fg)
                                .child(format!("+{added}")),
                        )
                        .child(
                            div()
                                .text_color(palette.diff_del_fg)
                                .child(format!("-{removed}")),
                        ),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("cp-diff-{id}").into()),
                        t(locale, UiText::HeaderDiff),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_diff.update(cx, |s, cx| {
                            s.store.diff_scope = DiffScope::Checkpoint(turn_index);
                            s.store.right_dock_open = true;
                            s.store.right_dock_tab = RightDockTab::Diff;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("cp-restore-{id}").into()),
                        tr(locale, "Restore", "还原"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let gref = git_ref_owned.clone();
                        st_restore.update(cx, |s, cx| {
                            s.restore_checkpoint_live(turn_index, gref, cx);
                        });
                    }),
                ),
        )
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
}

#[allow(clippy::too_many_arguments)]
fn render_approval_card(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    resolution: Option<ApprovalDecision>,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let is_high = tier == ApprovalTier::HighRisk;
    let accent = if is_high { palette.danger } else { palette.warning };
    let soft = if is_high {
        palette.danger_soft
    } else {
        palette.warning_soft
    };

    let id_once = id.to_string();
    let id_sess = id.to_string();
    let id_deny = id.to_string();
    let st_once = app_state.clone();
    let st_sess = app_state.clone();
    let st_deny = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_2p5()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(accent)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if is_high {
                                LucideIcon::ShieldAlert
                            } else {
                                LucideIcon::TriangleAlert
                            })
                            .size(palette.icon(15.0))
                            .text_color(accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(if is_high {
                                    tr(
                                        locale,
                                        "High-Risk Action Approval Required",
                                        "高风险操作需要人工审批",
                                    )
                                } else {
                                    tr(locale, "Approval Required", "需要审批")
                                }),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(soft)
                                .text_size(palette.fs(11.0))
                                .text_color(accent)
                                .child(tool_name.to_string()),
                        ),
                )
                .when_some(resolution, |this, dec| {
                    this.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(palette.bg_surface_elevated)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(dec.label_for(locale)),
                    )
                }),
        )
        .child(
            div()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(palette.bg_code)
                .border_1()
                .border_color(palette.border)
                .text_size(palette.fonts.xs)
                .text_color(palette.text_primary)
                .child(target.to_string()),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_secondary)
                .child(preview.to_string()),
        )
        .child(
            div()
                .text_size(palette.fs(11.0))
                .text_color(palette.text_muted)
                .child(reason.to_string()),
        )
        .when(resolution.is_none(), |this| {
            this.child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(if is_high {
                        action_button(
                            ElementId::Name(format!("appr-deny-{id}").into()),
                            tr(locale, "Deny (Safe default)", "拒绝（安全默认）"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_deny.clone();
                            st_deny.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                cx.notify();
                            });
                        })
                    } else {
                        action_button(
                            ElementId::Name(format!("appr-deny-{id}").into()),
                            tr(locale, "Deny", "拒绝"),
                            ControlTone::Danger,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_deny.clone();
                            st_deny.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                cx.notify();
                            });
                        })
                    })
                    .child(if is_high {
                        action_button(
                            ElementId::Name(format!("appr-once-{id}").into()),
                            tr(locale, "Confirm High-Risk Allow", "确认允许高风险操作"),
                            ControlTone::Danger,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_once.clone();
                            st_once.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::AllowOnce);
                                cx.notify();
                            });
                        })
                    } else {
                        action_button(
                            ElementId::Name(format!("appr-once-{id}").into()),
                            tr(locale, "Allow Once", "仅允许本次"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_once.clone();
                            st_once.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::AllowOnce);
                                cx.notify();
                            });
                        })
                    })
                    .when(!is_high, |row| {
                        row.child(
                            action_button(
                                ElementId::Name(format!("appr-sess-{id}").into()),
                                tr(locale, "Allow for Session", "本会话均允许"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let cid = id_sess.clone();
                                st_sess.update(cx, |s, cx| {
                                    s.store
                                        .resolve_approval(&cid, ApprovalDecision::AllowSession);
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_ask_user_card(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    submitted: bool,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let cid_sub = id.to_string();
    let st_sub = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_focus)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Clarifying Question", "需要确认的问题")),
                )
                .when(submitted, |this| {
                    this.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(palette.success_soft)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.success)
                            .child(tr(locale, "Answered", "已提交")),
                    )
                }),
        )
        .child(
            div()
                .text_size(palette.fonts.sm)
                .text_color(palette.text_secondary)
                .child(question.to_string()),
        )
        .child(v_flex().gap_1p5().children(options.iter().map(|opt| {
            let selected = selected_ids.iter().any(|s| s == &opt.id);
            let cid = id.to_string();
            let oid = opt.id.clone();
            let st = app_state.clone();

            h_flex()
                .id(ElementId::Name(format!("ask-{id}-{}", opt.id).into()))
                .cursor_pointer()
                .p_2p5()
                .gap_2p5()
                .items_start()
                .rounded_xl()
                .bg(if selected {
                    palette.bg_row_active
                } else {
                    palette.bg_canvas
                })
                .border_1()
                .border_color(if selected {
                    palette.accent
                } else {
                    palette.border
                })
                .on_click(move |_, _, cx| {
                    let c = cid.clone();
                    let o = oid.clone();
                    st.update(cx, |s, cx| {
                        s.store.toggle_ask_user_option(&c, &o);
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .mt_0p5()
                        .size(px(14.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if selected {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .bg(if selected {
                            palette.accent
                        } else {
                            gpui_kit::transparent_black()
                        }),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(opt.label.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(opt.description.clone()),
                        ),
                )
        })))
        .when(!submitted, |this| {
            this.child(
                h_flex().justify_end().child(
                    action_button(
                        ElementId::Name(format!("ask-submit-{id}").into()),
                        tr(locale, "Submit Answer", "提交回答"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let c = cid_sub.clone();
                        st_sub.update(cx, |s, cx| {
                            s.store.submit_ask_user(&c);
                            cx.notify();
                        });
                    }),
                ),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_plan_card(
    app_state: &Entity<AppState>,
    id: &str,
    title: &str,
    markdown: &str,
    steps: &[PlanStep],
    status: PlanStatus,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let segments = split_markdown_preserving_tables(markdown);
    let id_ok = id.to_string();
    let id_rev = id.to_string();
    let st_ok = app_state.clone();
    let st_rev = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_focus)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(palette.accent_soft)
                        .text_size(palette.fs(11.0))
                        .text_color(palette.accent)
                        .child(status.label_for(locale)),
                ),
        )
        .children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
            MarkdownSegment::Prose(chunk) => div()
                .w_full()
                .min_w_0()
                .child(render_selectable_markdown_chunk(
                    app_state,
                    &format!("plan-{id}-{idx}"),
                    chunk,
                    palette.fonts.sm,
                    palette.text_primary,
                    gpui_kit::relative(1.6),
                    palette,
                    locale,
                ))
                .into_any_element(),
            MarkdownSegment::CodeBlock { language, code } => render_treesitter_code_card(
                app_state,
                &format!("plan-{id}-{idx}"),
                &language,
                &code,
                highlighter,
                palette,
                locale,
            ),
            MarkdownSegment::Table { .. } => div().into_any_element(),
        }))
        .child(
            v_flex()
                .gap_1()
                .p_3()
                .rounded_xl()
                .bg(palette.bg_canvas)
                .border_1()
                .border_color(palette.border_subtle)
                .children(steps.iter().map(|step| {
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if step.completed {
                                LucideIcon::CircleCheck
                            } else {
                                LucideIcon::Clock
                            })
                            .size(palette.icon(13.0))
                            .text_color(if step.completed {
                                palette.success
                            } else {
                                palette.text_muted
                            }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(step.title.clone()),
                        )
                })),
        )
        .when(status == PlanStatus::Pending, |this| {
            this.child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        action_button(
                            ElementId::Name(format!("plan-rev-{id}").into()),
                            tr(locale, "Revise", "要求修改"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_rev.clone();
                            st_rev.update(cx, |s, cx| {
                                s.store.resolve_plan(&cid, false);
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("plan-ok-{id}").into()),
                            tr(locale, "Implement Plan", "执行方案"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Play))
                        .on_click(move |_, _, cx| {
                            let cid = id_ok.clone();
                            st_ok.update(cx, |s, cx| {
                                s.store.resolve_plan(&cid, true);
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_error_banner(
    app_state: &Entity<AppState>,
    id: &str,
    error_kind: ErrorKind,
    title: &str,
    detail: &str,
    recoverable: bool,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let id_dismiss = id.to_string();
    let id_retry_dismiss = id.to_string();
    let st_dismiss = app_state.clone();
    let st_retry = app_state.clone();
    let st_providers = app_state.clone();
    let st_selfcheck = app_state.clone();
    let st_err_cp = app_state.clone();
    let copy_err_text = format!("{title}\n{detail}");

    v_flex()
        .w_full()
        .p_4()
        .gap_2()
        .rounded_2xl()
        .bg(palette.danger_soft)
        .border_1()
        .border_color(palette.danger)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::CircleAlert)
                                .size(palette.icon(15.0))
                                .text_color(palette.danger),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.danger)
                                .child(title.to_string()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("err-copy-{id}").into()))
                                .cursor_pointer()
                                .px_1p5()
                                .py_0p5()
                                .gap_1()
                                .items_center()
                                .rounded_md()
                                .hover(|s| s.bg(palette.bg_canvas.opacity(0.6)))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_err_text.clone(),
                                    ));
                                    st_err_cp.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied error details", "已复制错误详情"),
                                            None,
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(palette.icon(11.0))
                                        .text_color(palette.danger),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.danger)
                                        .child(t(locale, UiText::ActionCopy)),
                                ),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(palette.bg_canvas)
                                .text_size(palette.fs(10.0))
                                .text_color(palette.danger)
                                .child(error_kind.badge_for(locale)),
                        ),
                ),
        )
        .child(
            div().w_full().min_w_0().child(
                BaseTextView::markdown(
                    ElementId::Name(format!("err-sel-{id}").into()),
                    detail.to_string(),
                )
                .selectable(true)
                .text_size(palette.fonts.xs)
                .text_color(palette.text_primary),
            ),
        )
        .when(recoverable, |this| {
            let is_auth = error_kind == ErrorKind::AuthExpired;
            this.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        action_button(
                            ElementId::Name(format!("err-retry-{id}").into()),
                            t(locale, UiText::ActionRetry),
                            ControlTone::Primary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::RefreshCw))
                        .on_click(move |_, _, cx| {
                            let bid = id_retry_dismiss.clone();
                            st_retry.update(cx, |s, cx| {
                                let prompt = s.store.last_user_prompt();
                                s.store.dismiss_error_banner(&bid);
                                if let Some(last_prompt) = prompt {
                                    s.submit_prompt_and_stream(last_prompt, cx);
                                } else {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(
                                            locale,
                                            "No previous prompt to retry",
                                            "没有可重试的上一条提示词",
                                        ),
                                        None,
                                    );
                                    cx.notify();
                                }
                            });
                        }),
                    )
                    .when(is_auth, |row| {
                        row.child(
                            action_button(
                                ElementId::Name(format!("err-providers-{id}").into()),
                                t(locale, UiText::ActionAddApiKey),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::KeyRound))
                            .on_click(move |_, _, cx| {
                                st_providers.update(cx, |s, cx| {
                                    s.store.primary_mode = PrimaryMode::Resources;
                                    s.store.resources_tab = ResourcesTab::Providers;
                                    s.store.add_provider_open = true;
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .child(
                        action_button(
                            ElementId::Name(format!("err-selfcheck-{id}").into()),
                            t(locale, UiText::ActionSelfCheck),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::ShieldAlert))
                        .on_click(move |_, _, cx| {
                            st_selfcheck.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Settings;
                                s.store.settings_tab = SettingsTab::Environment;
                                s.refresh_env_self_check(cx);
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("err-dismiss-{id}").into()),
                            t(locale, UiText::ActionDismiss),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let bid = id_dismiss.clone();
                            st_dismiss.update(cx, |s, cx| {
                                s.store.dismiss_error_banner(&bid);
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
}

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
