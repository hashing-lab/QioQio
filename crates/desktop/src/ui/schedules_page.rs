//! Native schedule library, editor and run history.
pub(crate) mod actions;
mod editor;
mod plans;
mod schedule_history;

use crate::domain::{
    ScheduleRunStatus, ScheduleSessionMode, ScheduledTask, WorkMode, format_countdown_label,
    format_local_timestamp, format_schedule_trigger_label, preview_next_runs,
};
use crate::i18n::{Locale, tr};
use crate::state::app_state::{ScheduleHistoryScope, SchedulePage};
use crate::state::{
    AppState, DesktopStore, ScheduleScope, ScheduleTriggerKind, local_tz_offset_secs,
};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
    style_floating_bubble,
};
use crate::ui::popover::FloatingPopover;
use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Disableable as _, TestSupportExt as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Window, div, px,
};

#[allow(clippy::too_many_arguments)]
pub fn render_schedules_page(
    app_state: &Entity<AppState>,
    nl_input: &Entity<InputState>,
    title_input: &Entity<InputState>,
    trigger_input: &Entity<InputState>,
    prompt_input: &Entity<TextareaState>,
    max_runs_input: &Entity<InputState>,
    palette: &DesktopPalette,
    viewport_width: gpui_kit::Pixels,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let available = f32::from(viewport_width) - crate::ui::sidebar::sidebar_width(store);
    let wide = available >= 900.0 && (palette.fonts.base_px < 19.0 || available >= 1050.0);
    let page = store.schedule_page;
    let body = if page == SchedulePage::Editor {
        let fields = editor::Fields {
            nl: nl_input,
            title: title_input,
            trigger: trigger_input,
            prompt: prompt_input,
            limit: max_runs_input,
        };
        editor::render(app_state, fields, palette, available >= 840.0, cx)
    } else {
        v_flex()
            .w_full()
            .h_full()
            .max_w(px(1160.))
            .min_h_0()
            .child(header(app_state, palette, cx))
            .child(if page == SchedulePage::History {
                schedule_history::render_schedule_history(app_state, palette, cx, wide)
                    .into_any_element()
            } else {
                plans::render(app_state, palette, wide, cx)
            })
            .into_any_element()
    };
    v_flex()
        .id("schedules-page")
        .size_full()
        .min_w_0()
        .min_h_0()
        .items_center()
        .px(px(if wide { 36. } else { 18. }))
        .py_5()
        .bg(palette.bg_canvas)
        .child(body)
        .test_support()
}

fn header(app: &Entity<AppState>, pal: &DesktopPalette, cx: &App) -> impl IntoElement {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let manual = app.clone();
    let chat = app.clone();
    let enabled = store.scheduled_tasks.iter().filter(|s| s.enabled).count();
    let total = store.scheduled_tasks.len();
    let count = match locale {
        Locale::ZhCn => format!("{total} 项 · {enabled} 项已启用"),
        Locale::EnUs => format!("{enabled} of {total} enabled"),
    };
    let history = store.schedule_page == SchedulePage::History;
    let tabs = [
        (
            false,
            "schedule-list-tab",
            LucideIcon::List,
            tr(locale, "Tasks", "任务列表"),
        ),
        (
            true,
            "schedule-history-tab",
            LucideIcon::Clock,
            tr(locale, "Run history", "运行记录"),
        ),
    ];
    v_flex()
        .w_full()
        .flex_shrink_0()
        .gap_4()
        .pb_3()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(180.))
                        .items_center()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(pal.fonts.lg)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(locale, "Schedules", "定时任务")),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_muted)
                                .child(count),
                        ),
                )
                .child(notices(app, pal, locale))
                .child(
                    action_button(
                        "sched-new",
                        tr(locale, "Create in chat", "对话创建"),
                        ControlTone::Secondary,
                        ControlSize::Default,
                        pal,
                    )
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        chat.update(cx, |s, cx| {
                            s.store.start_conversational_schedule_creation();
                            cx.notify();
                        })
                    }),
                )
                .child(
                    action_button(
                        "sched-new-manual",
                        tr(locale, "New schedule", "新建任务"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        pal,
                    )
                    .icon(Icon::new(LucideIcon::Plus))
                    .on_click(move |_, _, cx| {
                        manual.update(cx, |s, cx| {
                            s.store.open_schedule_editor(None);
                            cx.notify();
                        })
                    }),
                ),
        )
        .child(
            h_flex()
                .id("schedule-pages")
                .w_full()
                .items_center()
                .flex_wrap()
                .gap_2()
                .border_b_1()
                .border_color(pal.border_subtle)
                .children(tabs.into_iter().map(|(runs, id, ic, label)| {
                    let state = app.clone();
                    let selected = history == runs;
                    v_flex()
                        .pb_1()
                        .border_b_2()
                        .border_color(if selected {
                            pal.accent
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .child(
                            action_button(id, label, ControlTone::Ghost, ControlSize::Default, pal)
                                .icon(Icon::new(ic))
                                .aria_selected(selected)
                                .text_color(if selected {
                                    pal.text_primary
                                } else {
                                    pal.text_secondary
                                })
                                .on_click(move |_, _, cx| {
                                    state.update(cx, |s, cx| {
                                        if runs {
                                            s.store.open_schedule_history(None)
                                        } else {
                                            s.store.open_schedules_page()
                                        }
                                        cx.notify();
                                    })
                                }),
                        )
                }))
                .child(div().flex_1())
                .child(owner(app, store, pal))
                .test_support(),
        )
}

fn owner(app: &Entity<AppState>, store: &DesktopStore, pal: &DesktopPalette) -> impl IntoElement {
    let locale = store.active_locale();
    let configured = store.http_client.gateway_config().is_some();
    let waiting = store.schedule_receipts_waiting;
    let show_retry = configured && !store.schedule_daemon_confirmed;
    let st_retry = app.clone();
    let (label, dot) = if !configured {
        (tr(locale, "On this desktop", "本机调度"), pal.text_muted)
    } else if store.schedule_daemon_confirmed {
        (
            tr(locale, "Background scheduler connected", "后台调度已连接"),
            pal.success,
        )
    } else {
        (
            tr(locale, "Connecting to scheduler", "等待后台调度连接"),
            pal.warning,
        )
    };
    h_flex()
        .gap_2()
        .flex_wrap()
        .items_center()
        .when(waiting > 0, |row| {
            row.child(
                div()
                    .id("schedule-unconfirmed-receipts")
                    .text_size(pal.fonts.xs)
                    .text_color(pal.warning)
                    .child(match locale {
                        Locale::ZhCn => format!("{waiting} 条结果待确认"),
                        Locale::EnUs => format!("Pending results · {waiting}"),
                    })
                    .test_support(),
            )
        })
        .child(
            h_flex()
                .id("schedule-execution-owner")
                .items_center()
                .gap_1()
                .child(crate::ui::controls::status_label(
                    label,
                    pal.text_secondary,
                    dot,
                    pal,
                ))
                .when(show_retry, |row| {
                    let retry_tip = tr(locale, "Retry connection", "重新连接调度器");
                    row.child(
                        icon_button(
                            "sched-owner-retry",
                            LucideIcon::RefreshCw,
                            ControlSize::Compact,
                            pal,
                        )
                        .accessibility_label(retry_tip)
                        .tooltip(retry_tip)
                        .on_click(move |_, _, cx| {
                            st_retry.update(cx, |s, cx| {
                                s.refresh_schedules_from_daemon(cx);
                            });
                        }),
                    )
                })
                .test_support(),
        )
}

fn notices(app: &Entity<AppState>, pal: &DesktopPalette, locale: Locale) -> impl IntoElement {
    let app = app.clone();
    let p = *pal;
    FloatingPopover::new("schedule-notices")
        .align(Align::End)
        .trigger(
            action_button(
                "sched-notices-menu",
                tr(locale, "Notifications", "提醒"),
                ControlTone::Ghost,
                ControlSize::Default,
                pal,
            )
            .icon(Icon::new(LucideIcon::Bell)),
        )
        .content(move |_, _, cx| {
            let store = &app.read(cx).store;
            let failure = store.config.schedule_failure_notices;
            let project = store.active_project().filter(|project| {
                !project.is_remote()
                    && !project.root_path.is_empty()
                    && project.id != crate::domain::NO_PROJECT_ID
            });
            let state = app.clone();
            let failure_label = tr(locale, "Run failures", "运行失败");
            let readme_label = tr(locale, "README changes", "README 变更");
            let row = |title: &'static str, hint: String, switch: Switch| {
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_4()
                    .py_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(p.fonts.sm)
                                    .text_color(p.text_primary)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(p.fonts.xs)
                                    .text_color(p.text_secondary)
                                    .child(hint),
                            ),
                    )
                    .child(switch)
            };
            style_floating_bubble(
                v_flex()
                    .id("sched-notices-panel")
                    .w(px(332.))
                    .px_4()
                    .py_3()
                    .gap_1()
                    .child(
                        div()
                            .text_size(p.fonts.sm)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(tr(locale, "Desktop notifications", "桌面提醒")),
                    )
                    .child(row(
                        failure_label,
                        tr(
                            locale,
                            "Notify me when a task fails",
                            "任务失败时在桌面提醒我",
                        )
                        .into(),
                        Switch::new("schedule-notice-failures")
                            .checked(failure)
                            .accessibility_label(failure_label)
                            .on_change(move |checked, _, cx| {
                                state.update(cx, |s, cx| {
                                    s.store.config.schedule_failure_notices = *checked;
                                    s.store.save_config();
                                    cx.notify();
                                })
                            }),
                    ))
                    .when_some(project, |panel, project| {
                        let id = project.id.clone();
                        let state = app.clone();
                        let enabled = store.config.readme_notice_projects.contains(&id);
                        panel
                            .child(crate::ui::controls::bubble_divider(&p))
                            .child(row(
                                readme_label,
                                project.name.clone(),
                                Switch::new("schedule-notice-readme")
                                    .checked(enabled)
                                    .accessibility_label(readme_label)
                                    .on_change(move |_, _, cx| {
                                        state.update(cx, |s, cx| {
                                            s.store.toggle_readme_notice(&id);
                                            cx.notify();
                                        })
                                    }),
                            ))
                    })
                    .test_support(),
                &p,
            )
            .into_any_element()
        })
}
fn run_status_label(status: ScheduleRunStatus, locale: Locale) -> &'static str {
    match status {
        ScheduleRunStatus::Running => tr(locale, "Running", "运行中"),
        ScheduleRunStatus::Succeeded => tr(locale, "Succeeded", "成功"),
        ScheduleRunStatus::Failed => tr(locale, "Failed", "失败"),
        ScheduleRunStatus::Missed => tr(locale, "Missed", "错过"),
        ScheduleRunStatus::Queued => tr(locale, "Queued", "排队中"),
        ScheduleRunStatus::Idle => tr(locale, "Ready", "待运行"),
    }
}

fn work_mode_label(mode: WorkMode, locale: Locale) -> &'static str {
    match mode {
        WorkMode::Act => tr(locale, "Execute", "执行"),
        WorkMode::Plan => tr(locale, "Plan only", "仅规划"),
        WorkMode::Auto => tr(locale, "Auto", "自动"),
        WorkMode::FullAccess => tr(locale, "Full Access", "完全访问"),
    }
}
