use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::TextView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, px, rgb, rgba,
};

use crate::domain::*;
use crate::i18n::{Locale, UiText, t};
use crate::infra::config::DesktopConfig;
use crate::infra::markdown::{
    MarkdownBlock, MarkdownSegment, TextSpan, parse_markdown, split_markdown_segments,
};
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{AppState, PrimaryMode, ResourcesTab, SettingsTab};
use crate::theme::T3Palette;
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};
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
                    tooltip: format!("Prompt #{prompt_num} · {snippet}"),
                })
            }
            TimelineItem::CheckpointMarker {
                id,
                turn_index,
                summary,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("Checkpoint #{turn_index} · {summary}"),
            }),
            TimelineItem::ApprovalCard { id, tool_name, .. } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("Approval · {tool_name}"),
            }),
            TimelineItem::AskUserCard { id, question, .. } => {
                let snippet: String = question.chars().take(54).collect();
                Some(TimelineDot {
                    scroll_idx: idx,
                    item_id: id.clone(),
                    tooltip: format!("Question · {snippet}"),
                })
            }
            TimelineItem::ProposedPlanCard { id, title, .. } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("Plan · {title}"),
            }),
            TimelineItem::ErrorBanner {
                id,
                title,
                dismissed: false,
                ..
            } => Some(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                tooltip: format!("Error · {title}"),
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

    // Minimalist monochrome dot colors matching reference design
    let (dot_inactive, dot_dimmed, dot_hover, dot_active): (Hsla, Hsla, Hsla, Hsla) =
        if palette.is_dark {
            (
                rgb(0x323238).into(),
                rgba(0x32323888).into(),
                rgb(0x71717a).into(),
                rgb(0xd4d4d8).into(),
            )
        } else {
            (
                rgb(0xdcdce0).into(),
                rgba(0xdcdce099).into(),
                rgb(0xa1a1aa).into(),
                rgb(0x6e6e73).into(),
            )
        };

    let st_scroll_sync = app_state.clone();
    let rail_dots = dots.clone();
    let rail_handle = scroll_handle.clone();
    let st_rail_wheel = app_state.clone();
    let locale = app_state.read(cx).store.active_locale();
    let max_y = f32::from(scroll_handle.max_offset().y);
    let cur_y = f32::from(scroll_handle.offset().y);
    let distance_from_bottom = (max_y + cur_y).max(0.0);
    let show_scroll_bottom = max_y > 40.0 && distance_from_bottom > 48.0;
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
                            st_scroll_sync.update(cx, |s, cx| {
                                if s.store.focused_timeline_item_id.take().is_some() {
                                    cx.notify();
                                }
                            });
                        })
                        .pl(if total_dots >= 2 { px(12.0) } else { px(24.0) })
                        .pr_8()
                        .pt_6()
                        .pb_8()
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
                // Floating centered Scroll-to-Bottom button when scrolled upward
                .when(show_scroll_bottom, |wrap| {
                    wrap.child(
                        div()
                            .absolute()
                            .bottom_3()
                            .left_0()
                            .right_0()
                            .flex()
                            .justify_center()
                            .child(motion::animate_popover(
                                h_flex()
                                    .id("tl-scroll-bottom")
                                    .cursor_pointer()
                                    .h(px(28.0))
                                    .px_2p5()
                                    .gap_1()
                                    .items_center()
                                    .rounded_full()
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(palette.border)
                                    .shadow_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        jump_handle.scroll_to_bottom();
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        Icon::new(LucideIcon::ChevronDown)
                                            .size(palette.icon(13.0))
                                            .text_color(palette.text_primary),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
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

/// ZCode / Antigravity-inspired calm empty-thread hero directly above centered Composer.
pub fn render_empty_hero_header(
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
    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "workspace".to_string());
    let dev_mock = store.dev_mock_mode || DesktopConfig::dev_mock_enabled();
    let st_scratch = app_state.clone();

    let mut real_starters: Vec<(String, &'static str, bool)> = Vec::new();
    if env_blocking > 0 {
        real_starters.push((
            format!("Fix {env_blocking} setup issue(s)"),
            "__OPEN_ENV_CHECK__",
            true,
        ));
    } else {
        real_starters.push((
            t(locale, UiText::HeroStarterEnvCheck).to_owned(),
            "__OPEN_ENV_CHECK__",
            false,
        ));
    }
    if has_project {
        real_starters.push((
            t(locale, UiText::HeroStarterExplainRepo).to_owned(),
            "Summarize this repository's architecture, main modules, and build/test commands.",
            false,
        ));
        real_starters.push((
            t(locale, UiText::HeroStarterRunTests).to_owned(),
            "Run the workspace test suite and summarize any failures or warnings.",
            false,
        ));
        real_starters.push((
            t(locale, UiText::HeroStarterReviewDiff).to_owned(),
            "__OPEN_DIFF__",
            false,
        ));
    } else {
        real_starters.push((
            t(locale, UiText::HeroStarterOpenProject).to_owned(),
            "__OPEN_PALETTE__",
            false,
        ));
        real_starters.push((
            t(locale, UiText::ProvidersStartDaemon).to_owned(),
            "__START_DAEMON__",
            false,
        ));
    }

    let starter_pills = h_flex()
        .pt_2()
        .flex_wrap()
        .justify_center()
        .gap_1p5()
        .children(real_starters.into_iter().enumerate().map(|(idx, (label, action, urgent))| {
            let st = app_state.clone();
            div()
                .id(ElementId::Name(format!("empty-starter-{idx}").into()))
                .cursor_pointer()
                .px_3()
                .py_1p5()
                .rounded_full()
                .bg(if urgent {
                    palette.danger_soft
                } else {
                    palette.bg_surface
                })
                .border_1()
                .border_color(if urgent {
                    palette.danger
                } else {
                    palette.border_subtle
                })
                .text_size(palette.fonts.xs)
                .text_color(if urgent {
                    palette.danger
                } else {
                    palette.text_secondary
                })
                .hover(|s| {
                    s.bg(palette.bg_surface_elevated)
                        .text_color(palette.text_primary)
                        .border_color(palette.border_focus)
                })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| match action {
                        "__OPEN_ENV_CHECK__" => {
                            s.store.primary_mode = crate::state::PrimaryMode::Settings;
                            s.store.settings_tab = crate::state::SettingsTab::Environment;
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
                .child(label)
                .test_support()
        }));

    let quick_chips = [
        ("Streaming", PresetId::ActiveStreamingTurn),
        ("Tool Storm", PresetId::ToolExecutionStorm),
        ("Approval", PresetId::PendingHighRiskApproval),
        ("Plan", PresetId::PlanModeReview),
        ("Multi-Diff", PresetId::MultiFileDiffAndCheckpoints),
    ];

    motion::animate_message_enter(
        v_flex()
            .w_full()
            .items_center()
            .pb_5()
            .gap_2()
            .child(
                div()
                    .text_size(palette.fonts.hero)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(format!(
                        "{} {project_name}",
                        t(locale, UiText::HeroGreetingPrefix)
                    )),
            )
            .child(
                div()
                    .id("hero-start-without-project")
                    .cursor_pointer()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .hover(|s| s.text_color(palette.text_secondary))
                    .on_click(move |_, _, cx| {
                        st_scratch.update(cx, |s, cx| {
                            s.store.onboarding_open = true;
                            cx.notify();
                        });
                    })
                    .child(t(locale, UiText::WelcomeSub)),
            )
            .child(starter_pills)
            .when(dev_mock, |col| {
                col.child(
                    v_flex()
                        .pt_2()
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
                                .gap_1p5()
                                .children(quick_chips.into_iter().map(|(label, preset)| {
                                    let st = app_state.clone();
                                    div()
                                        .id(ElementId::Name(
                                            format!("empty-chip-{preset:?}").into(),
                                        ))
                                        .cursor_pointer()
                                        .px_2p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(palette.warning_soft)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.warning)
                                        .hover(|s| {
                                            s.bg(palette.bg_surface_elevated)
                                                .border_color(palette.warning)
                                        })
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
            }),
        "anim-empty-hero",
    )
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
        )
        .into_any_element(),
        TimelineItem::AssistantTurn {
            id,
            model_id,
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

fn render_user_message(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    id: &str,
    text: &str,
    chips: &[ContextChip],
    timestamp: &str,
    palette: &T3Palette,
) -> impl IntoElement {
    let copy_user = text.to_string();
    let copy_btn_text = text.to_string();
    let revert_msg_id = id.to_string();
    let st_copy = app_state.clone();
    let st_copy_btn = app_state.clone();
    let st_revert = app_state.clone();
    let inp_revert = composer_input.clone();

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
                    .text_size(palette.fonts.body)
                    .text_color(palette.text_primary),
                )
                .context_menu(move |menu, _, _| {
                    let msg = copy_user.clone();
                    let st = st_copy.clone();
                    menu.item(
                        PopupMenuItem::new("Copy message")
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(msg.clone()));
                                st.update(cx, |s, cx| {
                                    s.store.push_toast(ToastLevel::Info, "Copied message", None);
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
                        .tooltip(|window, cx| Tooltip::new("Copy prompt").build(window, cx))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_btn_text.clone()));
                            st_copy_btn.update(cx, |s, cx| {
                                s.store.push_toast(ToastLevel::Info, "Copied message", None);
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
                            Tooltip::new("Revert & edit prompt").build(window, cx)
                        })
                        .on_click(move |_, window, cx| {
                            let mid = revert_msg_id.clone();
                            let restored = st_revert.update(cx, |s, cx| {
                                let res = s.store.revert_thread_to_user_message(&mid);
                                cx.notify();
                                res
                            });
                            if let Some(txt) = restored {
                                inp_revert.update(cx, |i, cx| i.set_value(txt, window, cx));
                            }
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
fn render_assistant_turn(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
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
                PopupMenuItem::new("Copy response (Markdown)")
                    .icon(Icon::new(LucideIcon::Copy))
                    .disabled(md.trim().is_empty())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(ToastLevel::Info, "Copied response", None);
                            cx.notify();
                        });
                    }),
            );
            if ctx_has_work_log {
                m = m.item(
                    PopupMenuItem::new("Toggle work log")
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
                                .child(format!(
                                    "Working for {:.0}s",
                                    tb.duration_ms as f64 / 1000.0
                                )),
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
                                                format!(
                                                    "Working ({running} active · {step_count} steps)"
                                                )
                                            } else {
                                                format!(
                                                    "Worked for {:.1}s · {step_count} steps",
                                                    total_ms as f64 / 1000.0
                                                )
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
                                    render_work_log_row(app_state, id, entry, palette)
                                })),
                            ElementId::Name(format!("anim-wl-body-{id}").into()),
                        ))
                    }),
            )
        })
        // Hybrid Markdown Body: selectable `TextView::markdown` for prose + Tree-sitter highlighted CodeBlocks + hairline Tables
        .child(
            v_flex()
                .gap_3()
                .when(!markdown.trim().is_empty(), |col| {
                    let segments = split_markdown_segments(markdown);
                    col.children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
                        MarkdownSegment::Prose(chunk) => div()
                            .w_full()
                            .min_w_0()
                            .child(
                                TextView::markdown(
                                    ElementId::Name(format!("asst-md-{id}-{idx}").into()),
                                    chunk,
                                )
                                .selectable(true)
                                .text_size(palette.fonts.body)
                                .text_color(palette.text_primary),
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
                        MarkdownSegment::Table { headers, rows } => {
                            render_hairline_table(headers, rows, palette)
                        }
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
            let brand = BrandIcon::for_provider_or_model(model_id);
            let has_tokens = tokens_in > 0 || tokens_out > 0;
            let token_tooltip = format!(
                "{tokens_in} in · {tokens_out} out ({cached_tokens} cached) · ${cost_usd:.4}"
            );
            h_flex()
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
                                            "Copied response",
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
                        .child(render_brand_icon(brand, palette.icon(12.0), palette))
                        .child(model_id.to_string())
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
                        .child(Icon::new(icon).size(palette.icon(12.0)).text_color(palette.text_muted))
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
            this.child(
                v_flex()
                    .px_4()
                    .py_2()
                    .gap_1p5()
                    .bg(palette.bg_code)
                    .child(
                        div()
                            .text_size(palette.fs(11.0))
                            .text_color(palette.text_secondary)
                            .child(entry.summary),
                    )
                    .child(
                        div()
                            .text_size(palette.fs(11.0))
                            .text_color(palette.text_muted)
                            .child(entry.detail_output),
                    )
                    .when(entry.diff_stats.is_some(), |inner| {
                        inner.child(
                            h_flex().justify_end().child(
                                Button::new(ElementId::Name(
                                    format!("wl-open-diff-{}", entry.id).into(),
                                ))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::Diff))
                                .label("View in Diff")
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

fn render_treesitter_code_card(
    app_state: &Entity<AppState>,
    key: &str,
    language: &str,
    code: &str,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> AnyElement {
    let highlighted = highlighter.highlight(language, code);
    let copy_code = code.to_owned();
    let st_cp = app_state.clone();
    let lang_label = if language.trim().is_empty() {
        "text".to_owned()
    } else {
        language.to_owned()
    };

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(palette.bg_code)
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(30.0))
                .px_3()
                .items_center()
                .justify_between()
                .bg(palette.bg_surface)
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(lang_label),
                )
                .child(
                    Button::new(ElementId::Name(format!("copy-code-{key}").into()))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(LucideIcon::Copy))
                        .label(t(locale, UiText::ActionCopy))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_code.clone()));
                            st_cp.update(cx, |s, cx| {
                                s.store.push_toast(ToastLevel::Info, "Copied code", None);
                                cx.notify();
                            });
                        }),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .px_3p5()
                .py_2p5()
                .gap_0p5()
                .children(highlighted.into_iter().enumerate().map(|(ln, line)| {
                    h_flex()
                        .gap_3()
                        .text_size(palette.fonts.code)
                        .child(
                            div()
                                .w(px(24.0))
                                .flex_shrink_0()
                                .text_right()
                                .text_color(palette.text_muted.opacity(0.55))
                                .child(format!("{}", ln + 1)),
                        )
                        .child(h_flex().flex_wrap().min_w_0().children(line.tokens.into_iter().map(
                            |tok| {
                                div()
                                    .text_color(palette.syntax_color(tok.scope))
                                    .child(tok.text)
                            },
                        )))
                })),
        )
        .into_any_element()
}

fn render_hairline_table(
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    palette: &T3Palette,
) -> AnyElement {
    let row_count = rows.len();
    v_flex()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .items_start()
                .bg(palette.bg_surface)
                .border_b_1()
                .border_color(palette.border_subtle)
                .children(headers.into_iter().map(|h| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .w_0()
                        .px_3()
                        .py_2()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(h)
                })),
        )
        .children(rows.into_iter().enumerate().map(|(ridx, row)| {
            h_flex()
                .w_full()
                .items_start()
                .when(ridx + 1 < row_count, |r| {
                    r.border_b_1().border_color(palette.border_subtle)
                })
                .children(row.into_iter().map(|cell| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .w_0()
                        .px_3()
                        .py_2()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(cell)
                }))
        }))
        .into_any_element()
}

fn render_markdown_block(
    app_state: &Entity<AppState>,
    key: &str,
    block: MarkdownBlock,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> AnyElement {
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let size = match level {
                1 => palette.fs(18.0),
                2 => palette.fs(16.0),
                _ => palette.fs(14.5),
            };
            render_spans_line(spans, palette)
                .text_size(size)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .into_any_element()
        }
        MarkdownBlock::Paragraph { spans } => render_spans_line(spans, palette)
            .text_size(palette.fs(14.0))
            .text_color(palette.text_primary)
            .into_any_element(),
        MarkdownBlock::BlockQuote { spans } => div()
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(palette.border_focus)
            .text_color(palette.text_secondary)
            .child(render_spans_line(spans, palette).text_size(palette.fonts.xs))
            .into_any_element(),
        MarkdownBlock::List { ordered, items } => v_flex()
            .gap_1()
            .pl_2()
            .children(items.into_iter().enumerate().map(|(i, item)| {
                let marker = match item.checked {
                    Some(true) => "☑".to_string(),
                    Some(false) => "☐".to_string(),
                    None if ordered => format!("{}.", i + 1),
                    None => "•".to_string(),
                };
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(if item.checked == Some(true) {
                                palette.success
                            } else {
                                palette.text_muted
                            })
                            .child(marker),
                    )
                    .child(
                        render_spans_line(item.spans, palette)
                            .flex_1()
                            .text_size(palette.fs(14.0))
                            .text_color(palette.text_primary),
                    )
            }))
            .into_any_element(),
        MarkdownBlock::Table { headers, rows } => render_hairline_table(headers, rows, palette),
        MarkdownBlock::CodeBlock { language, code } => {
            render_treesitter_code_card(app_state, key, &language, &code, highlighter, palette, locale)
        }
        MarkdownBlock::ThematicBreak => div()
            .h(px(1.0))
            .w_full()
            .bg(palette.border_subtle)
            .into_any_element(),
    }
}

fn render_spans_line(spans: Vec<TextSpan>, palette: &T3Palette) -> gpui_kit::Div {
    let mut full_text = String::new();
    let mut highlights: Vec<(std::ops::Range<usize>, gpui_kit::HighlightStyle)> = Vec::new();
    for span in spans {
        let start = full_text.len();
        if span.code {
            full_text.push(' ');
            full_text.push_str(&span.text);
            full_text.push(' ');
        } else {
            full_text.push_str(&span.text);
        }
        let end = full_text.len();
        if start == end {
            continue;
        }
        let mut style = gpui_kit::HighlightStyle::default();
        let mut has_style = false;
        if span.bold {
            style.font_weight = Some(gpui_kit::FontWeight::SEMIBOLD);
            has_style = true;
        }
        if span.code {
            style.background_color = Some(palette.bg_row_active);
            style.color = Some(palette.text_primary);
            has_style = true;
        } else if span.link_url.is_some() {
            style.color = Some(palette.accent);
            has_style = true;
        }
        if has_style {
            highlights.push((start..end, style));
        }
    }
    div()
        .w_full()
        .min_w_0()
        .child(gpui_kit::StyledText::new(full_text).with_highlights(highlights))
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
                        .child(format!("Checkpoint #{turn_index}")),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .child(format!("{files_changed} files · {summary}")),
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
                    Button::new(ElementId::Name(format!("cp-diff-{id}").into()))
                        .ghost()
                        .xsmall()
                        .label("Diff")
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
                    Button::new(ElementId::Name(format!("cp-restore-{id}").into()))
                        .ghost()
                        .xsmall()
                        .label("Restore")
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
                                    "High-Risk Action Approval Required"
                                } else {
                                    "Approval Required"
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
                            .child(dec.label()),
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
                        Button::new(ElementId::Name(format!("appr-deny-{id}").into()))
                            .outline()
                            .small()
                            .label("Deny (Safe default)")
                            .on_click(move |_, _, cx| {
                                let cid = id_deny.clone();
                                st_deny.update(cx, |s, cx| {
                                    s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                    cx.notify();
                                });
                            })
                    } else {
                        Button::new(ElementId::Name(format!("appr-deny-{id}").into()))
                            .danger()
                            .small()
                            .label("Deny")
                            .on_click(move |_, _, cx| {
                                let cid = id_deny.clone();
                                st_deny.update(cx, |s, cx| {
                                    s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                    cx.notify();
                                });
                            })
                    })
                    .child(if is_high {
                        Button::new(ElementId::Name(format!("appr-once-{id}").into()))
                            .danger()
                            .small()
                            .label("Confirm High-Risk Allow")
                            .on_click(move |_, _, cx| {
                                let cid = id_once.clone();
                                st_once.update(cx, |s, cx| {
                                    s.store.resolve_approval(&cid, ApprovalDecision::AllowOnce);
                                    cx.notify();
                                });
                            })
                    } else {
                        Button::new(ElementId::Name(format!("appr-once-{id}").into()))
                            .primary()
                            .small()
                            .label("Allow Once")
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
                            Button::new(ElementId::Name(format!("appr-sess-{id}").into()))
                                .outline()
                                .small()
                                .label("Allow for Session")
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

fn render_ask_user_card(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    submitted: bool,
    palette: &T3Palette,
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
                        .child("Clarifying Question"),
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
                            .child("Answered"),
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
                    Button::new(ElementId::Name(format!("ask-submit-{id}").into()))
                        .primary()
                        .small()
                        .label("Submit Answer")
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
    let blocks = parse_markdown(markdown);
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
                        .child(status.label()),
                ),
        )
        .children(blocks.into_iter().enumerate().map(|(idx, b)| {
            render_markdown_block(
                app_state,
                &format!("plan-{id}-{idx}"),
                b,
                highlighter,
                palette,
                locale,
            )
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
                        Button::new(ElementId::Name(format!("plan-rev-{id}").into()))
                            .outline()
                            .small()
                            .label("Revise")
                            .on_click(move |_, _, cx| {
                                let cid = id_rev.clone();
                                st_rev.update(cx, |s, cx| {
                                    s.store.resolve_plan(&cid, false);
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("plan-ok-{id}").into()))
                            .primary()
                            .small()
                            .icon(Icon::new(LucideIcon::Play))
                            .label("Implement Plan")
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
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(palette.bg_canvas)
                        .text_size(palette.fs(10.0))
                        .text_color(palette.danger)
                        .child(error_kind.badge()),
                ),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_primary)
                .child(detail.to_string()),
        )
        .when(recoverable, |this| {
            let is_auth = error_kind == ErrorKind::AuthExpired;
            this.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new(ElementId::Name(format!("err-retry-{id}").into()))
                            .primary()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::RefreshCw))
                            .label(t(locale, UiText::ActionRetry))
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
                                            "No previous prompt to retry",
                                            None,
                                        );
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                    .when(is_auth, |row| {
                        row.child(
                            Button::new(ElementId::Name(format!("err-providers-{id}").into()))
                                .outline()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::KeyRound))
                                .label(t(locale, UiText::ActionAddApiKey))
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
                        Button::new(ElementId::Name(format!("err-selfcheck-{id}").into()))
                            .outline()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::ShieldAlert))
                            .label(t(locale, UiText::ActionSelfCheck))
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
                        Button::new(ElementId::Name(format!("err-dismiss-{id}").into()))
                            .ghost()
                            .xsmall()
                            .label(t(locale, UiText::ActionDismiss))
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
