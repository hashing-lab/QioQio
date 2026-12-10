//! 原生 GPUI 定时计划（Schedule）管理与创建/编辑弹窗。
//!
//! 支持：
//! - 触发模式分段切换：`Once`（一次性）/ `Interval`（定时间隔 >=60s）/ `Cron`（5 字段表达式）
//! - 常用快捷预设芯片 + 实时校验 + 未来 3 次触发时间预览（`preview_next_runs`）
//! - 作用域（当前对话 / 当前项目）与执行权限模式（`Act` / `Plan` / `Auto`）
//! - 已有任务列表：启停、立即执行、编辑、删除及最近运行状态

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::domain::{
    ScheduleRunStatus, WorkMode, format_countdown_label, format_local_timestamp,
    format_schedule_trigger_label, preview_next_runs,
};
use crate::i18n::{Locale, tr};
use crate::state::{
    AppState, DesktopStore, ScheduleScope, ScheduleTriggerKind, local_tz_offset_secs,
};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
    style_floating_bubble,
};
use crate::ui::motion;

#[allow(clippy::too_many_arguments)]
pub fn render_schedule_modal(
    app_state: &Entity<AppState>,
    title_input: &Entity<InputState>,
    trigger_input: &Entity<InputState>,
    prompt_input: &Entity<InputState>,
    max_runs_input: &Entity<InputState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let draft = store.schedule_draft.clone();
    let schedules = store.scheduled_tasks.clone();
    let recent_runs = store.schedule_recent_runs.clone();
    let title_by_id: std::collections::HashMap<String, String> = schedules
        .iter()
        .map(|s| (s.id.clone(), s.title.clone()))
        .collect();
    let daemon_online = store.http_client.gateway_config().is_some();
    let now_ms = Utc::now().timestamp_millis();
    let tz = local_tz_offset_secs();

    let cur_trigger_text = trigger_input.read(cx).value().to_string();
    let preview_res = DesktopStore::parse_draft_trigger(
        draft.trigger_kind,
        &cur_trigger_text,
        now_ms,
        tz,
    )
    .map(|trig| preview_next_runs(&trig, now_ms, tz, 3));

    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_kind = app_state.clone();
    let st_scope = app_state.clone();
    let st_mode = app_state.clone();
    let st_submit = app_state.clone();
    let st_reset = app_state.clone();
    let inp_title_sub = title_input.clone();
    let inp_trig_sub = trigger_input.clone();
    let inp_prompt_sub = prompt_input.clone();
    let inp_max_runs_sub = max_runs_input.clone();

    let kind_idx = match draft.trigger_kind {
        ScheduleTriggerKind::Once => 0,
        ScheduleTriggerKind::Interval => 1,
        ScheduleTriggerKind::Cron => 2,
    };
    let scope_idx = match draft.scope {
        ScheduleScope::ActiveThread => 0,
        ScheduleScope::ActiveProject => 1,
    };
    let mode_idx = match draft.work_mode {
        WorkMode::Act => 0,
        WorkMode::Plan => 1,
        WorkMode::Auto => 2,
    };

    let presets: &[(&str, &str)] = match draft.trigger_kind {
        ScheduleTriggerKind::Once => &[("5m", "+5m"), ("15m", "+15m"), ("1h", "+1h"), ("2h", "+2h")],
        ScheduleTriggerKind::Interval => &[("10m", "10m"), ("30m", "30m"), ("1h", "1h"), ("6h", "6h")],
        ScheduleTriggerKind::Cron => &[
            ("@daily", "@daily"),
            ("0 9 * * MON-FRI", "0 9 * * MON-FRI"),
            ("0 */2 * * *", "0 */2 * * *"),
        ],
    };

    let trigger_hint = match draft.trigger_kind {
        ScheduleTriggerKind::Once => tr(
            locale,
            "Relative delay (e.g. 10m, 2h) or local time (YYYY-MM-DD HH:MM)",
            "相对延迟（如 10m、2h）或本地时间（YYYY-MM-DD HH:MM）",
        ),
        ScheduleTriggerKind::Interval => tr(
            locale,
            "Repeat interval (minimum 60s, e.g. 15m, 1h, 1d)",
            "重复间隔（最短 60s，如 15m、1h、1d）",
        ),
        ScheduleTriggerKind::Cron => tr(
            locale,
            "5-field Cron (e.g. 0 9 * * MON-FRI) or macro (@hourly, @daily, @weekly)",
            "5 字段 Cron（如 0 9 * * MON-FRI）或宏（@hourly、@daily、@weekly）",
        ),
    };

    let inp_trig_kind = trigger_input.clone();
    let modal_card = style_floating_bubble(
        v_flex()
            .id("schedule-modal")
            .w(px(600.0))
            .max_h(px(640.0))
            .p_4()
            .gap_3()
            .overflow_hidden()
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            }),
        palette,
    )
    .rounded_xl()
    // Header
    .child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::CalendarClock)
                            .size(palette.icon(16.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(if draft.editing_id.is_some() {
                                tr(locale, "Edit Schedule", "编辑定时计划")
                            } else {
                                tr(locale, "Schedules", "定时计划管理")
                            }),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(if daemon_online {
                                palette.success_soft
                            } else {
                                palette.bg_row_hover
                            })
                            .text_size(palette.fonts.micro)
                            .text_color(if daemon_online {
                                palette.success
                            } else {
                                palette.text_muted
                            })
                            .child(if daemon_online {
                                tr(locale, "Synced with qioqiod", "已连接 qioqiod 后台调度")
                            } else {
                                tr(locale, "Local Desktop Scheduler", "本地桌面调度")
                            }),
                    ),
            )
            .child(
                icon_button(
                    "schedule-modal-close",
                    LucideIcon::X,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    st_close.update(cx, |s, cx| {
                        s.store.close_schedule_modal();
                        cx.notify();
                    });
                }),
            ),
    )
    // Form body + Existing list inside scrollable area
    .child(
        v_flex()
            .id("schedule-modal-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            // 1. Form card
            .child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_2p5()
                    .rounded_lg()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    // Trigger kind + Scope + WorkMode
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(segmented_control(
                                "sched-kind-seg",
                                vec![
                                    SegmentedOption {
                                        id: "sched-kind-once".into(),
                                        label: ScheduleTriggerKind::Once.label_for(locale).into(),
                                        icon: None,
                                    },
                                    SegmentedOption {
                                        id: "sched-kind-interval".into(),
                                        label: ScheduleTriggerKind::Interval
                                            .label_for(locale)
                                            .into(),
                                        icon: None,
                                    },
                                    SegmentedOption {
                                        id: "sched-kind-cron".into(),
                                        label: ScheduleTriggerKind::Cron.label_for(locale).into(),
                                        icon: None,
                                    },
                                ],
                                kind_idx,
                                ControlSize::Compact,
                                palette,
                                move |idx, window, cx| {
                                    let next_kind = match idx {
                                        0 => ScheduleTriggerKind::Once,
                                        2 => ScheduleTriggerKind::Cron,
                                        _ => ScheduleTriggerKind::Interval,
                                    };
                                    let default_expr = match next_kind {
                                        ScheduleTriggerKind::Once => "15m",
                                        ScheduleTriggerKind::Interval => "30m",
                                        ScheduleTriggerKind::Cron => "0 9 * * 1-5",
                                    };
                                    st_kind.update(cx, |s, cx| {
                                        s.store.schedule_draft.trigger_kind = next_kind;
                                        s.store.schedule_draft.error = None;
                                        cx.notify();
                                    });
                                    inp_trig_kind.update(cx, |i, cx| {
                                        i.set_value(default_expr, window, cx);
                                    });
                                },
                            ))
                            .child(segmented_control(
                                "sched-scope-seg",
                                vec![
                                    SegmentedOption {
                                        id: "sched-scope-thread".into(),
                                        label: ScheduleScope::ActiveThread.label_for(locale).into(),
                                        icon: None,
                                    },
                                    SegmentedOption {
                                        id: "sched-scope-proj".into(),
                                        label: ScheduleScope::ActiveProject
                                            .label_for(locale)
                                            .into(),
                                        icon: None,
                                    },
                                ],
                                scope_idx,
                                ControlSize::Compact,
                                palette,
                                move |idx, _, cx| {
                                    st_scope.update(cx, |s, cx| {
                                        s.store.schedule_draft.scope = if idx == 0 {
                                            ScheduleScope::ActiveThread
                                        } else {
                                            ScheduleScope::ActiveProject
                                        };
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    // Title + MaxRuns + WorkMode row
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_secondary)
                                            .child(tr(locale, "Title (optional)", "任务标题（可选）")),
                                    )
                                    .child(Input::new(title_input).cleanable(false)),
                            )
                            .child(
                                v_flex()
                                    .w(px(88.0))
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_secondary)
                                            .child(tr(locale, "Max Runs", "次数上限")),
                                    )
                                    .child(Input::new(max_runs_input).cleanable(false)),
                            )
                            .child(
                                v_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_secondary)
                                            .child(tr(locale, "Mode", "执行模式")),
                                    )
                                    .child(segmented_control(
                                        "sched-mode-seg",
                                        vec![
                                            SegmentedOption {
                                                id: "sched-mode-act".into(),
                                                label: "Act".into(),
                                                icon: None,
                                            },
                                            SegmentedOption {
                                                id: "sched-mode-plan".into(),
                                                label: "Plan".into(),
                                                icon: None,
                                            },
                                            SegmentedOption {
                                                id: "sched-mode-auto".into(),
                                                label: "Auto".into(),
                                                icon: None,
                                            },
                                        ],
                                        mode_idx,
                                        ControlSize::Compact,
                                        palette,
                                        move |idx, _, cx| {
                                            st_mode.update(cx, |s, cx| {
                                                s.store.schedule_draft.work_mode = match idx {
                                                    1 => WorkMode::Plan,
                                                    2 => WorkMode::Auto,
                                                    _ => WorkMode::Act,
                                                };
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    // Trigger expression + quick presets
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_secondary)
                                            .child(tr(locale, "Schedule Trigger", "触发规则")),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .children(presets.iter().enumerate().map(
                                                |(i, (val, label))| {
                                                    let val_s = (*val).to_owned();
                                                    let inp_p = trigger_input.clone();
                                                    div()
                                                        .id(ElementId::Name(
                                                            format!("sched-preset-{i}").into(),
                                                        ))
                                                        .cursor_pointer()
                                                        .px_1p5()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.bg_row_hover)
                                                        .hover(|s| s.bg(palette.bg_row_active))
                                                        .font_family(palette.mono_font_family)
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_secondary)
                                                        .on_click(move |_, window, cx| {
                                                            let v = val_s.clone();
                                                            inp_p.update(cx, |inp, cx| {
                                                                inp.set_value(v, window, cx);
                                                            });
                                                        })
                                                        .child(*label)
                                                },
                                            )),
                                    ),
                            )
                            .child(Input::new(trigger_input).cleanable(false))
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(trigger_hint),
                            )
                            // Live next-3-runs preview
                            .child(match preview_res {
                                Ok(runs) if !runs.is_empty() => {
                                    let formatted = runs
                                        .iter()
                                        .map(|ms| format_local_timestamp(*ms, now_ms, tz))
                                        .collect::<Vec<_>>()
                                        .join(" · ");
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Icon::new(LucideIcon::Clock)
                                                .size(palette.icon(11.0))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.accent)
                                                .child(match locale {
                                                    Locale::EnUs => format!("Next: {formatted}"),
                                                    Locale::ZhCn => format!("接下来：{formatted}"),
                                                }),
                                        )
                                        .into_any_element()
                                }
                                Ok(_) => div().into_any_element(),
                                Err(err) => div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.danger)
                                    .child(err)
                                    .into_any_element(),
                            }),
                    )
                    // Prompt input
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_secondary)
                                    .child(tr(locale, "Prompt to Execute", "定时执行的指令")),
                            )
                            .child(Input::new(prompt_input).cleanable(false)),
                    )
                    .when_some(draft.error.clone(), |col, err| {
                        col.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.danger)
                                .child(err),
                        )
                    })
                    // Submit row
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .when(draft.editing_id.is_some(), |row| {
                                row.child(
                                    action_button(
                                        "sched-cancel-edit",
                                        tr(locale, "New Instead", "取消编辑"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_reset.update(cx, |s, cx| {
                                            s.store.open_schedule_modal(None);
                                            cx.notify();
                                        });
                                    }),
                                )
                            })
                            .child(
                                action_button(
                                    "sched-save-btn",
                                    if draft.editing_id.is_some() {
                                        tr(locale, "Save Changes", "保存修改")
                                    } else {
                                        tr(locale, "Create Schedule", "创建定时任务")
                                    },
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let t = inp_title_sub.read(cx).value().to_string();
                                    let tr_v = inp_trig_sub.read(cx).value().to_string();
                                    let p = inp_prompt_sub.read(cx).value().to_string();
                                    let mr_v = inp_max_runs_sub.read(cx).value().to_string();
                                    st_submit.update(cx, |s, cx| {
                                        s.submit_schedule_draft_live(t, tr_v, p, mr_v, cx);
                                    });
                                }),
                            ),
                    ),
            )
            // 2. Existing schedules list
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(match locale {
                                Locale::EnUs => format!("Configured Schedules ({})", schedules.len()),
                                Locale::ZhCn => format!("已配置定时任务 ({})", schedules.len()),
                            }),
                    )
                    .when(schedules.is_empty(), |col| {
                        col.child(
                            div()
                                .px_3()
                                .py_3()
                                .rounded_lg()
                                .bg(palette.bg_surface)
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No scheduled tasks yet. Create one above or ask the AI using the schedule tool.",
                                    "暂无定时任务。可在上方创建，或直接让 AI 调用 schedule 工具为你排程。",
                                )),
                        )
                    })
                    .children(schedules.into_iter().map(|sched| {
                        let sid_t = sched.id.clone();
                        let sid_r = sched.id.clone();
                        let sid_e = sched.id.clone();
                        let sid_d = sched.id.clone();
                        let st_t = app_state.clone();
                        let st_r = app_state.clone();
                        let st_e = app_state.clone();
                        let st_d = app_state.clone();
                        let trig_lbl = format_schedule_trigger_label(
                            &sched.trigger,
                            now_ms,
                            sched.tz_offset_secs,
                            locale,
                        );
                        let next_lbl = sched
                            .next_run_at_ms
                            .filter(|_| sched.enabled)
                            .map(|ms| format_countdown_label(now_ms, ms, locale))
                            .unwrap_or_else(|| tr(locale, "Paused", "已暂停").to_owned());
                        let status_color = match sched.last_status {
                            ScheduleRunStatus::Running => palette.status_running,
                            ScheduleRunStatus::Failed => palette.danger,
                            ScheduleRunStatus::Succeeded => palette.success,
                            ScheduleRunStatus::Missed | ScheduleRunStatus::Queued => {
                                palette.warning
                            }
                            ScheduleRunStatus::Idle => palette.accent,
                        };
                        let runs_badge = match (sched.run_count, sched.max_runs) {
                            (c, Some(max)) => Some(format!("{c}/{max}")),
                            (c, None) if c > 0 => Some(match locale {
                                Locale::EnUs => format!("{c} runs"),
                                Locale::ZhCn => format!("已跑 {c} 次"),
                            }),
                            _ => None,
                        };
                        let badge_text = match runs_badge {
                            Some(rb) => format!("{trig_lbl} · {next_lbl} · {rb}"),
                            None => format!("{trig_lbl} · {next_lbl}"),
                        };

                        h_flex()
                            .id(ElementId::Name(format!("sched-row-{}", sched.id).into()))
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .rounded_lg()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(status_color),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(sched.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.bg_row_hover)
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(badge_text),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(sched.prompt.clone()),
                                    )
                                    .when_some(sched.last_error.clone(), |c, e| {
                                        c.child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.danger)
                                                .child(e),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        icon_button(
                                            ElementId::Name(
                                                format!("sched-modal-toggle-{}", sched.id).into(),
                                            ),
                                            if sched.enabled {
                                                LucideIcon::Pause
                                            } else {
                                                LucideIcon::Play
                                            },
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(if sched.enabled {
                                            tr(locale, "Pause", "暂停")
                                        } else {
                                            tr(locale, "Resume", "恢复")
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_t.update(cx, |s, cx| {
                                                s.toggle_schedule_enabled_live(sid_t.clone(), cx);
                                            });
                                        }),
                                    )
                                    .child(
                                        icon_button(
                                            ElementId::Name(
                                                format!("sched-modal-run-{}", sched.id).into(),
                                            ),
                                            LucideIcon::RefreshCw,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(tr(locale, "Run now", "立即运行"))
                                        .on_click(move |_, _, cx| {
                                            st_r.update(cx, |s, cx| {
                                                s.run_schedule_now_live(sid_r.clone(), cx);
                                            });
                                        }),
                                    )
                                    .child(
                                        icon_button(
                                            ElementId::Name(
                                                format!("sched-modal-edit-{}", sched.id).into(),
                                            ),
                                            LucideIcon::SlidersHorizontal,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(tr(locale, "Edit", "编辑"))
                                        .on_click(move |_, _, cx| {
                                            st_e.update(cx, |s, cx| {
                                                s.store.open_schedule_modal(Some(sid_e.clone()));
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(
                                        icon_button(
                                            ElementId::Name(
                                                format!("sched-modal-del-{}", sched.id).into(),
                                            ),
                                            LucideIcon::Trash,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(tr(locale, "Delete", "删除"))
                                        .on_click(move |_, _, cx| {
                                            st_d.update(cx, |s, cx| {
                                                s.delete_schedule_live(sid_d.clone(), cx);
                                            });
                                        }),
                                    ),
                            )
                            .test_support()
                    })),
            )
            // 3. Recent execution history
            .when(!recent_runs.is_empty(), |col| {
                col.child(
                    v_flex()
                        .id("schedule-recent-runs")
                        .w_full()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(match locale {
                                    Locale::EnUs => format!(
                                        "Recent Runs ({})",
                                        recent_runs.len().min(10)
                                    ),
                                    Locale::ZhCn => format!(
                                        "最近执行记录 ({})",
                                        recent_runs.len().min(10)
                                    ),
                                }),
                        )
                        .children(recent_runs.into_iter().take(10).map(|rec| {
                            let dot_color = match rec.status {
                                ScheduleRunStatus::Running => palette.status_running,
                                ScheduleRunStatus::Failed => palette.danger,
                                ScheduleRunStatus::Succeeded => palette.success,
                                ScheduleRunStatus::Missed | ScheduleRunStatus::Queued => {
                                    palette.warning
                                }
                                ScheduleRunStatus::Idle => palette.text_muted,
                            };
                            let status_lbl = match rec.status {
                                ScheduleRunStatus::Running => tr(locale, "Running", "运行中"),
                                ScheduleRunStatus::Succeeded => tr(locale, "Succeeded", "成功"),
                                ScheduleRunStatus::Failed => tr(locale, "Failed", "失败"),
                                ScheduleRunStatus::Missed => tr(locale, "Missed", "已跳过"),
                                ScheduleRunStatus::Queued => tr(locale, "Queued", "排队中"),
                                ScheduleRunStatus::Idle => tr(locale, "Idle", "空闲"),
                            };
                            let sched_title = title_by_id
                                .get(&rec.schedule_id)
                                .cloned()
                                .unwrap_or_else(|| rec.schedule_id.clone());
                            let when_str = format_local_timestamp(rec.started_at_ms, now_ms, tz);
                            let dur_str = rec
                                .finished_at_ms
                                .map(|f| {
                                    let s = f.saturating_sub(rec.started_at_ms) / 1000;
                                    format!("{s}s")
                                })
                                .unwrap_or_else(|| "…".to_owned());
                            let detail = rec.error.clone().or(rec.summary.clone());

                            h_flex()
                                .id(ElementId::Name(format!("sched-run-{}", rec.id).into()))
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(palette.fonts.micro)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_primary)
                                                        .child(sched_title),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "{status_lbl} · {} · {when_str} ({dur_str})",
                                                            rec.executor
                                                        )),
                                                ),
                                        )
                                        .when_some(detail, |c, d| {
                                            let is_err = rec.error.is_some();
                                            c.child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(if is_err {
                                                        palette.danger
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .child(d),
                                            )
                                        }),
                                )
                                .test_support()
                        }))
                        .test_support(),
                )
            }),
    )
    .test_support();

    motion::animate_modal_backdrop(
        div()
            .id("schedule-modal-backdrop")
            .size_full()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.close_schedule_modal();
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                modal_card,
                "anim-schedule-modal-card",
            )),
        "anim-schedule-modal-bg",
    )
}
