//! QioQio native schedules page: list, editor, and run history.
//!
//! 支持：
//! - 触发模式分段切换：`Once`（一次性）/ `Interval`（定时间隔 >=60s）/ `Cron`（5 字段表达式）
//! - 常用快捷预设芯片 + 实时校验 + 未来 3 次触发时间预览（`preview_next_runs`）
//! - 作用域（当前对话 / 当前项目）与执行权限模式（`Act` / `Plan` / `Auto`）
//! - 已有任务列表：启停、立即执行、编辑、删除及最近运行状态

mod schedule_history;

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, div, px,
};

use crate::domain::{
    ScheduleRunStatus, ScheduleSessionMode, WorkMode, format_countdown_label,
    format_local_timestamp, format_schedule_trigger_label, preview_next_runs,
};
use crate::i18n::{Locale, tr};
use crate::state::app_state::{ScheduleHistoryScope, SchedulePage};
use crate::state::{
    AppState, DesktopStore, ScheduleScope, ScheduleTriggerKind, local_tz_offset_secs,
};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{ControlSize, ControlTone, SegmentedOption, action_button};

#[allow(clippy::too_many_arguments)]
pub fn render_schedules_page(
    app_state: &Entity<AppState>,
    nl_input: &Entity<InputState>,
    title_input: &Entity<InputState>,
    trigger_input: &Entity<InputState>,
    prompt_input: &Entity<InputState>,
    max_runs_input: &Entity<InputState>,
    palette: &DesktopPalette,
    viewport_width: gpui_kit::Pixels,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let draft = store.schedule_draft.clone();
    let schedules = store.scheduled_tasks.clone();
    let plan_count = schedules.len();
    let enabled_count = schedules.iter().filter(|plan| plan.enabled).count();
    let wide = f32::from(viewport_width)
        - if store.sidebar_open {
            store.config.sidebar_width
        } else {
            0.0
        }
        >= 825.0;
    let next_width = px(124.0);
    let status_width = px(105.0);
    let actions_width = px(286.0);
    let plans_with_history: std::collections::HashSet<&str> = store
        .schedule_local_recent_runs
        .iter()
        .chain(store.visible_daemon_schedule_history())
        .map(|record| record.schedule_id.as_str())
        .collect();
    let daemon_configured = store.http_client.gateway_config().is_some();
    let daemon_online = daemon_configured && store.schedule_daemon_confirmed;
    let waiting_receipts = store.schedule_receipts_waiting;
    let now_ms = Utc::now().timestamp_millis();
    let tz = local_tz_offset_secs();

    let page = store.schedule_page;
    let is_editor = page == SchedulePage::Editor;
    let preview_res = is_editor.then(|| {
        let cur_trigger_text = trigger_input.read(cx).value().to_string();
        DesktopStore::parse_draft_trigger(draft.trigger_kind, &cur_trigger_text, now_ms, tz)
            .map(|trig| preview_next_runs(&trig, now_ms, tz, 3))
    });
    let return_to_workspace = store.schedule_editor_return_to_workspace;
    let editing = draft.editing_id.is_some();
    let advanced = store.schedule_advanced_open;
    let delete_target = store.schedule_delete_target.clone();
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
        ScheduleScope::DedicatedThread => 0,
        ScheduleScope::ExistingThread => 1,
        ScheduleScope::NewThreadEachRun => 2,
    };
    let active_proj_id = store.active_project().map(|p| p.id.clone());
    let eligible_threads: Vec<(String, String)> = store
        .eligible_schedule_target_threads(active_proj_id.as_deref())
        .into_iter()
        .map(|t| (t.id.clone(), t.display_title(locale).to_owned()))
        .collect();
    let selected_target_label = draft
        .target_thread_id
        .as_deref()
        .and_then(|tid| {
            store
                .threads
                .iter()
                .find(|t| t.id == tid && !t.archived && !t.is_multi_agent_room())
                .map(|t| t.display_title(locale).to_owned())
        })
        .unwrap_or_else(|| {
            tr(locale, "Choose a conversation…", "选择已有对话…").to_owned()
        });
    let bound_thread_titles: std::collections::HashMap<String, (String, String)> = schedules
        .iter()
        .filter_map(|sched| {
            if sched.effective_session_mode() != ScheduleSessionMode::ReuseThread {
                return None;
            }
            let tid = sched.thread_id.as_deref()?;
            let title = store.bound_thread_title_for_schedule(sched)?;
            Some((sched.id.clone(), (tid.to_owned(), title)))
        })
        .collect();
    let mode_idx = match draft.work_mode {
        WorkMode::Act => 0,
        WorkMode::Plan => 1,
        WorkMode::Auto => 2,
        WorkMode::FullAccess => 3,
    };

    let presets: &[(&str, &str)] = match draft.trigger_kind {
        ScheduleTriggerKind::Once => {
            &[("5m", "+5m"), ("15m", "+15m"), ("1h", "+1h"), ("2h", "+2h")]
        }
        ScheduleTriggerKind::Interval => {
            &[("10m", "10m"), ("30m", "30m"), ("1h", "1h"), ("6h", "6h")]
        }
        ScheduleTriggerKind::Cron => &[
            ("@daily", "@daily"),
            ("0 9 * * MON-FRI", "0 9 * * MON-FRI"),
            ("0 */2 * * *", "0 */2 * * *"),
        ],
    };

    let trigger_hint = match draft.trigger_kind {
        ScheduleTriggerKind::Once => tr(
            locale,
            "Delay or local time (YYYY-MM-DD HH:MM)",
            "填延迟时长或本地时间（YYYY-MM-DD HH:MM）。",
        ),
        ScheduleTriggerKind::Interval => tr(
            locale,
            "Minimum interval: 60s",
            "最短间隔 60 秒",
        ),
        ScheduleTriggerKind::Cron => tr(
            locale,
            "Example: CRON_TZ=Asia/Shanghai 0 9 * * MON-FRI. Without a zone, uses a fixed offset.",
            "例如 CRON_TZ=Asia/Shanghai 0 9 * * MON-FRI。不填时区时沿用固定时差。",
        ),
    };

    let inp_trig_kind = trigger_input.clone();
    let st_new = app_state.clone();
    let st_new_manual = app_state.clone();
    let st_back = app_state.clone();
    let st_notices = app_state.clone();
    let failure_notices = store.config.schedule_failure_notices;
    let readme_project = store
        .active_project()
        .filter(|project| {
            !project.is_remote()
                && !project.root_path.is_empty()
                && project.id != crate::domain::NO_PROJECT_ID
        })
        .map(|project| {
            (
                project.id.clone(),
                store.config.readme_notice_projects.contains(&project.id),
            )
        });

    let st_tab = app_state.clone();
    let advanced_state = app_state.clone();
    let option_label = tr(locale, "More options · AI fill", "更多选项 · AI 填写");

    let st_nl = app_state.clone();
    let inp_nl = nl_input.clone();
    let st_target_pick = app_state.clone();
    let eligible_for_menu = eligible_threads.clone();
    let eligible_for_scope = eligible_threads.clone();

    let mut advanced_summary = Vec::new();
    if draft.work_mode != WorkMode::Act {
        advanced_summary.push(work_mode_label(draft.work_mode, locale).to_owned());
    }
    if let Ok(limit) = max_runs_input.read(cx).value().trim().parse::<u32>()
        && limit > 0
    {
        advanced_summary.push(match locale {
            Locale::ZhCn => format!("最多 {limit} 次"),
            Locale::EnUs if limit == 1 => "1 run max".to_owned(),
            Locale::EnUs => format!("{limit} runs max"),
        });
    }

    let nl_bar = v_flex()
        .id("sched-nl-bar")
        .w_full()
        .gap_1()
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_secondary)
                .child(tr(locale, "Describe a schedule", "用一句话描述定时任务")),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(nl_input).cleanable(true)),
                )
                .child(
                    action_button(
                        "sched-nl-parse-btn",
                        if draft.nl_in_flight {
                            tr(locale, "Parsing…", "解析中…")
                        } else {
                            tr(locale, "AI Fill", "AI 填写")
                        },
                        ControlTone::Ghost,
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Sparkles))
                    .disabled(draft.nl_in_flight)
                    .on_click(move |_, _, cx| {
                        let text = inp_nl.read(cx).value().to_string();
                        st_nl.update(cx, |s, cx| {
                            s.parse_schedule_nl_draft_live(text, cx);
                        });
                    }),
                ),
        )
        .when_some(draft.nl_error.clone(), |col, err| {
            col.child(
                div()
                    .id("sched-nl-error")
                    .text_size(palette.fonts.micro)
                    .text_color(palette.danger)
                    .child(err)
                    .test_support(),
            )
        })
        .test_support();
    let editor = v_flex()
        .id("schedule-editor")
        .w_full()
        .gap_4()
        // Prompt input
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_secondary)
                        .child(tr(locale, "Task", "任务内容")),
                )
                .child(Input::new(prompt_input).cleanable(false)),
        )
        // Session binding strategy (3-way: Dedicated persistent thread / Existing thread / New each run)
        .child(
            v_flex()
                .id("sched-session-strategy")
                .w_full()
                .gap_1p5()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_secondary)
                        .child(tr(locale, "Conversation", "对话")),
                )
                .child(schedule_choices(
                    "sched-scope-seg",
                    vec![
                        SegmentedOption {
                            id: "sched-scope-dedicated".into(),
                            label: tr(locale, "Dedicated", "专属对话").into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: "sched-scope-thread".into(),
                            label: tr(locale, "Existing", "已有对话").into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: "sched-scope-proj".into(),
                            label: tr(locale, "New each run", "每次新建").into(),
                            icon: None,
                        },
                    ],
                    scope_idx,
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        let first_eligible = eligible_for_scope.first().map(|(id, _)| id.clone());
                        st_scope.update(cx, |s, cx| {
                            s.store.schedule_draft.scope = match idx {
                                0 => ScheduleScope::DedicatedThread,
                                1 => ScheduleScope::ExistingThread,
                                _ => ScheduleScope::NewThreadEachRun,
                            };
                            if s.store.schedule_draft.scope == ScheduleScope::ExistingThread
                                && s.store.schedule_draft.target_thread_id.is_none()
                            {
                                s.store.schedule_draft.target_thread_id = first_eligible.clone();
                            }
                            s.store.schedule_draft.error = None;
                            cx.notify();
                        });
                    },
                ))
                .when(
                    advanced && draft.scope == ScheduleScope::DedicatedThread,
                    |col| {
                        col.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Keeps the same conversation across runs.",
                                    "后续运行沿用同一对话。",
                                )),
                        )
                    },
                )
                .when(draft.scope == ScheduleScope::ExistingThread, |col| {
                    let current_tid = draft.target_thread_id.clone();
                    col.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                action_button(
                                    "sched-target-thread-picker",
                                    selected_target_label.clone(),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ChevronDown))
                                .on_click(move |ev, window, cx| {
                                    let mut menu = ContextMenuBuilder::new("sched-target-threads");
                                    if eligible_for_menu.is_empty() {
                                        menu = menu.item(
                                            "sched-target-empty",
                                            tr(
                                                locale,
                                                "No single-agent conversations in this project",
                                                "当前项目暂无可绑定的单人对话",
                                            ),
                                            None,
                                            |_, _| {},
                                        );
                                    } else {
                                        for (tid, title) in &eligible_for_menu {
                                            let st_pick = st_target_pick.clone();
                                            let pick_id = tid.clone();
                                            let checked =
                                                current_tid.as_deref() == Some(tid.as_str());
                                            menu = menu.item(
                                                format!("sched-target-{tid}"),
                                                title.clone(),
                                                checked.then_some(LucideIcon::Check),
                                                move |_, cx| {
                                                    st_pick.update(cx, |s, cx| {
                                                        s.store.schedule_draft.target_thread_id =
                                                            Some(pick_id.clone());
                                                        s.store.schedule_draft.error = None;
                                                        cx.notify();
                                                    });
                                                },
                                            );
                                        }
                                    }
                                    open_context_menu(
                                        &st_target_pick,
                                        ev.position(),
                                        menu,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Single-agent conversations only",
                                        "仅支持单人对话",
                                    )),
                            ),
                    )
                })
                .when(
                    advanced && draft.scope == ScheduleScope::NewThreadEachRun,
                    |col| {
                        col.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Each run starts without previous messages.",
                                    "不沿用之前的消息。",
                                )),
                        )
                    },
                )
                .test_support(),
        )
        .when_some(draft.error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.danger)
                    .child(err),
            )
        })
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(schedule_choices(
                    "sched-kind-seg",
                    vec![
                        SegmentedOption {
                            id: "sched-kind-once".into(),
                            label: tr(locale, "Once", "单次").into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: "sched-kind-interval".into(),
                            label: tr(locale, "Interval", "间隔").into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: "sched-kind-cron".into(),
                            label: "Cron".into(),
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
                        if st_kind.read(cx).store.schedule_draft.trigger_kind == next_kind {
                            return;
                        }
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
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_secondary)
                                        .child(tr(locale, "When to run", "运行时间")),
                                )
                                .child(h_flex().items_center().gap_1().children(
                                    presets.iter().map(|(val, label)| {
                                        let val_s = (*val).to_owned();
                                        let inp_p = trigger_input.clone();
                                        action_button(
                                            format!("sched-preset-{val_s}"),
                                            *label,
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(
                                            move |_, window, cx| {
                                                let v = val_s.clone();
                                                inp_p.update(cx, |inp, cx| {
                                                    inp.set_value(v, window, cx);
                                                });
                                            },
                                        )
                                    }),
                                )),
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
                            Some(Ok(runs)) if !runs.is_empty() => {
                                let formatted = runs
                                    .iter()
                                    .take(if advanced { 3 } else { 1 })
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
                                                Locale::ZhCn => format!("下次：{formatted}"),
                                            }),
                                    )
                                    .into_any_element()
                            }
                            Some(Err(err)) => div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.danger)
                                .child(err)
                                .into_any_element(),
                            _ => div().into_any_element(),
                        }),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(
                            action_button(
                                "sched-advanced",
                                if advanced {
                                    tr(locale, "Fewer options", "收起选项")
                                } else {
                                    option_label
                                },
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                advanced_state.update(cx, |s, cx| {
                                    s.store.schedule_advanced_open =
                                        !s.store.schedule_advanced_open;
                                    cx.notify();
                                })
                            }),
                        )
                        .when(!advanced && !advanced_summary.is_empty(), |row| {
                            row.child(
                                div()
                                    .id("sched-options-summary")
                                    .test_support()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_secondary)
                                    .child(advanced_summary.join(" · ")),
                            )
                        }),
                )
                .when(
                    advanced || draft.nl_in_flight || draft.nl_error.is_some(),
                    |fields| fields.child(nl_bar),
                )
                .when(advanced, |fields| {
                    fields.child(
                        v_flex()
                            .id("sched-advanced-fields")
                            .gap_3()
                            // Title + MaxRuns + WorkMode row
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(132.0))
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(
                                                        locale,
                                                        "Title (optional)",
                                                        "任务标题（可选）",
                                                    )),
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
                                            .child(schedule_choices(
                                                "sched-mode-seg",
                                                vec![
                                                    SegmentedOption {
                                                        id: "sched-mode-act".into(),
                                                        label: work_mode_label(
                                                            WorkMode::Act,
                                                            locale,
                                                        )
                                                        .into(),
                                                        icon: None,
                                                    },
                                                    SegmentedOption {
                                                        id: "sched-mode-plan".into(),
                                                        label: work_mode_label(
                                                            WorkMode::Plan,
                                                            locale,
                                                        )
                                                        .into(),
                                                        icon: None,
                                                    },
                                                    SegmentedOption {
                                                        id: "sched-mode-auto".into(),
                                                        label: work_mode_label(
                                                            WorkMode::Auto,
                                                            locale,
                                                        )
                                                        .into(),
                                                        icon: None,
                                                    },
                                                    SegmentedOption {
                                                        id: "sched-mode-full-access".into(),
                                                        label: work_mode_label(
                                                            WorkMode::FullAccess,
                                                            locale,
                                                        )
                                                        .into(),
                                                        icon: None,
                                                    },
                                                ],
                                                mode_idx,
                                                ControlSize::Compact,
                                                palette,
                                                move |idx, _, cx| {
                                                    st_mode.update(cx, |s, cx| {
                                                        s.store.schedule_draft.work_mode = match idx
                                                        {
                                                            1 => WorkMode::Plan,
                                                            2 => WorkMode::Auto,
                                                            3 => WorkMode::FullAccess,
                                                            _ => WorkMode::Act,
                                                        };
                                                        cx.notify();
                                                    });
                                                },
                                            )),
                                    ),
                            )
                            .test_support(),
                    )
                }),
        )
        .when(advanced, |col| {
            col.child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "Runs missed by more than five minutes are skipped.",
                        "错过超过 5 分钟的执行会被跳过。",
                    )),
            )
        })
        .test_support();

    let editor_footer = h_flex()
        .w_full()
        .items_center()
        .justify_end()
        .gap_2()
        .child(
            action_button(
                "sched-cancel-edit",
                tr(locale, "Cancel", "取消"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .on_click(move |_, _, cx| {
                st_reset.update(cx, |s, cx| {
                    s.store.close_schedule_editor();
                    cx.notify();
                });
            }),
        )
        .child(
            action_button(
                "sched-save-btn",
                if draft.editing_id.is_some() {
                    tr(locale, "Save changes", "保存修改")
                } else {
                    tr(locale, "Create schedule", "创建定时任务")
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
        );

    let list = v_flex()
        .id("schedule-plans")
        .w_full()
        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
        .overflow_hidden()
        .when(wide && plan_count > 0, |table| {
            table.child(
                h_flex()
                    .id("schedule-plan-columns")
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .bg(palette.bg_row_hover)
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_secondary)
                    .child(div().flex_1().min_w_0().child(tr(locale, "Schedule", "定时任务")))
                    .child(div().w(next_width).flex_shrink_0().child(tr(
                        locale,
                        "Next run",
                        "下次执行",
                    )))
                    .child(div().w(status_width).flex_shrink_0().child(tr(
                        locale,
                        "Last result",
                        "最近状态",
                    )))
                    .child(
                        div()
                            .w(actions_width)
                            .flex_shrink_0()
                            .text_right()
                            .child(tr(locale, "Actions", "操作")),
                    )
                    .test_support(),
            )
        })
        .when(schedules.is_empty(), |col| {
            col.child(
                div()
                    .p_6()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "No schedules yet. Create one to run a task at a set time.",
                        "还没有定时任务。可新建定时任务，让任务在指定时间运行。",
                    )),
            )
        })
        .children(schedules.into_iter().enumerate().map(|(index, sched)| {
            let sid_t = sched.id.clone();
            let sid_r = sched.id.clone();
            let sid_e = sched.id.clone();
            let sid_d = sched.id.clone();
            let st_t = app_state.clone();
            let st_r = app_state.clone();
            let st_e = app_state.clone();
            let st_d = app_state.clone();
            let trig_lbl =
                format_schedule_trigger_label(&sched.trigger, now_ms, sched.tz_offset_secs, locale);
            let next_lbl = if !sched.enabled {
                tr(locale, "Paused", "已暂停").to_owned()
            } else if let Some(at) = sched.next_run_at_ms {
                format_countdown_label(now_ms, at, locale)
            } else {
                tr(locale, "No upcoming run", "没有下一次运行").to_owned()
            };
            let status_color = match sched.last_status {
                ScheduleRunStatus::Running => palette.status_running,
                ScheduleRunStatus::Failed => palette.danger,
                ScheduleRunStatus::Succeeded => palette.success,
                ScheduleRunStatus::Missed | ScheduleRunStatus::Queued => palette.warning,
                ScheduleRunStatus::Idle => palette.accent,
            };
            let status_label = if sched.enabled {
                run_status_label(sched.last_status, locale)
            } else {
                tr(locale, "Paused", "已暂停")
            };
            let bound_thread = bound_thread_titles.get(&sched.id).cloned();
            let session_meta = match (&bound_thread, sched.effective_session_mode()) {
                (Some((_, th_title)), _) => match locale {
                    Locale::ZhCn => format!("持久对话：{th_title}"),
                    Locale::EnUs => format!("Thread: {th_title}"),
                },
                (None, ScheduleSessionMode::NewThreadEachRun) => {
                    tr(locale, "New thread each run", "每次新建对话").to_owned()
                }
                (None, ScheduleSessionMode::ReuseThread) => {
                    tr(locale, "Unbound thread", "未绑定对话").to_owned()
                }
            };
            let trig_with_session = format!("{trig_lbl} · {session_meta}");
            let next_meta = if sched.enabled {
                format!("{trig_with_session} · {next_lbl} · {status_label}")
            } else {
                format!("{trig_with_session} · {next_lbl}")
            };
            let confirming = delete_target.as_deref() == Some(sched.id.as_str());
            let menu_state = app_state.clone();
            let st_cancel = app_state.clone();
            let menu_id = sched.id.clone();
            let has_history = plans_with_history.contains(sched.id.as_str());
            let scope = ScheduleHistoryScope {
                id: sched.id.clone(),
                title: sched.title.clone(),
            };
            let history_state = app_state.clone();
            let open_thread_state = app_state.clone();
            let open_thread_menu_state = app_state.clone();
            let open_tid_btn = bound_thread.as_ref().map(|(tid, _)| tid.clone());
            let open_tid_menu = open_tid_btn.clone();

            h_flex()
                .id(ElementId::Name(format!("sched-row-{}", sched.id).into()))
                .w_full()
                .px_4()
                .py_3()
                .gap_3()
                .items_center()
                .when(index + 1 < plan_count, |row| {
                    row.border_b_1().border_color(palette.border_subtle)
                })
                .hover(|row| row.bg(palette.bg_row_hover))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .truncate()
                                .text_size(palette.fonts.body)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(sched.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(if wide { trig_with_session } else { next_meta }),
                        )
                        .when_some(sched.last_error.clone(), |col, error| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.danger)
                                    .child(error),
                            )
                        }),
                )
                .when(wide, |row| {
                    row.child(
                        div()
                            .w(next_width)
                            .flex_shrink_0()
                            .truncate()
                            .text_size(palette.fonts.sm)
                            .text_color(palette.text_primary)
                            .child(next_lbl),
                    )
                    .child(
                        crate::ui::controls::status_label(
                            status_label,
                            if sched.enabled { status_color } else { palette.text_secondary },
                            if sched.enabled { status_color } else { palette.text_muted },
                            palette,
                        ).w(status_width).flex_shrink_0(),
                    )
                })
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .when(wide, |actions| actions.w(actions_width).justify_end())
                        .when(!confirming, |actions| {
                            actions
                                .when_some(open_tid_btn.clone(), |row, target_tid| {
                                    let st_open = open_thread_state.clone();
                                    row.child(
                                        action_button(
                                            format!("sched-row-open-thread-{menu_id}"),
                                            tr(locale, "Open chat", "打开对话"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_open.update(cx, |state, cx| {
                                                state.store.open_schedule_thread(&target_tid);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .when(has_history, |row| {
                                    row.child(
                                        action_button(
                                            format!("sched-row-history-{menu_id}"),
                                            tr(locale, "History", "记录"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .accessibility_label(tr(
                                            locale,
                                            "View this plan's run history",
                                            "查看这条计划的运行记录",
                                        ))
                                        .on_click(
                                            move |_, _, cx| {
                                                history_state.update(cx, |state, cx| {
                                                    state
                                                        .store
                                                        .open_schedule_history(Some(scope.clone()));
                                                    cx.notify();
                                                })
                                            },
                                        ),
                                    )
                                })
                                .child(
                                    action_button(
                                        format!("sched-row-run-{menu_id}"),
                                        tr(locale, "Run now", "立即运行"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            st_r.update(cx, |s, cx| {
                                                s.run_schedule_now_live(sid_r.clone(), cx)
                                            });
                                        },
                                    ),
                                )
                                .child(
                                    action_button(
                                        format!("sched-row-menu-{menu_id}"),
                                        tr(locale, "More", "更多"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(
                                        move |ev, window, cx| {
                                            let st_t = st_t.clone();
                                            let st_e = st_e.clone();
                                            let st_d = st_d.clone();
                                            let tid = sid_t.clone();
                                            let eid = sid_e.clone();
                                            let did = sid_d.clone();
                                            let mut menu = ContextMenuBuilder::new(format!(
                                                "schedule-actions-{menu_id}"
                                            ));
                                            if let Some(target_tid) = open_tid_menu.clone() {
                                                let st_open = open_thread_menu_state.clone();
                                                menu = menu.item(
                                                    "schedule-open-thread",
                                                    tr(locale, "Open conversation", "打开对话"),
                                                    None,
                                                    move |_, cx| {
                                                        st_open.update(cx, |s, cx| {
                                                            s.store.open_schedule_thread(&target_tid);
                                                            cx.notify();
                                                        });
                                                    },
                                                );
                                            }
                                            let menu = menu
                                                .item(
                                                    "schedule-edit",
                                                tr(locale, "Edit…", "编辑…"),
                                                None,
                                                move |_, cx| {
                                                    st_e.update(cx, |s, cx| {
                                                        s.store.open_schedule_editor(Some(
                                                            eid.clone(),
                                                        ));
                                                        cx.notify();
                                                    });
                                                },
                                            )
                                            .item(
                                                "schedule-toggle",
                                                if sched.enabled {
                                                    tr(locale, "Pause", "暂停")
                                                } else {
                                                    tr(locale, "Resume", "恢复")
                                                },
                                                None,
                                                move |_, cx| {
                                                    st_t.update(cx, |s, cx| {
                                                        s.toggle_schedule_enabled_live(
                                                            tid.clone(),
                                                            cx,
                                                        )
                                                    });
                                                },
                                            )
                                            .separator()
                                            .danger_item(
                                                "schedule-delete",
                                                tr(locale, "Delete…", "删除…"),
                                                None,
                                                move |_, cx| {
                                                    st_d.update(cx, |s, cx| {
                                                        s.store.schedule_delete_target =
                                                            Some(did.clone());
                                                        cx.notify();
                                                    });
                                                },
                                            );
                                            open_context_menu(
                                                &menu_state,
                                                ev.position(),
                                                menu,
                                                window,
                                                cx,
                                            );
                                        },
                                    ),
                                )
                        })
                        .when(confirming, |actions| {
                            let confirm_state = app_state.clone();
                            let confirm_id = sched.id.clone();
                            actions
                                .child(
                                    action_button(
                                        "sched-delete-cancel",
                                        tr(locale, "Cancel", "取消"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            st_cancel.update(cx, |s, cx| {
                                                s.store.schedule_delete_target = None;
                                                cx.notify();
                                            })
                                        },
                                    ),
                                )
                                .child(
                                    action_button(
                                        "sched-delete-confirm",
                                        tr(locale, "Delete schedule", "删除定时任务"),
                                        ControlTone::Danger,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            confirm_state.update(cx, |s, cx| {
                                                if s.store.schedule_delete_target.as_deref()
                                                    == Some(confirm_id.as_str())
                                                {
                                                    s.store.schedule_delete_target = None;
                                                    s.delete_schedule_live(confirm_id.clone(), cx);
                                                }
                                                cx.notify();
                                            })
                                        },
                                    ),
                                )
                        }),
                )
                .test_support()
        }))
        .test_support();
    let title = match (is_editor, editing) {
        (true, true) => tr(locale, "Edit schedule", "编辑定时任务"),
        (true, false) => tr(locale, "New schedule", "新建定时任务"),
        (false, _) if page == SchedulePage::History => tr(locale, "Run history", "运行记录"),
        _ => tr(locale, "Schedules", "定时任务"),
    };
    let page_subtitle = match page {
        SchedulePage::List if plan_count > 0 => Some(match locale {
            Locale::ZhCn => format!("{plan_count} 个定时任务 · {enabled_count} 个已启用"),
            Locale::EnUs => format!("{plan_count} schedules · {enabled_count} enabled"),
        }),
        SchedulePage::Editor if editing || !draft.enabled => Some(
            if draft.enabled {
                tr(locale, "Enabled", "已启用")
            } else {
                tr(locale, "Paused", "已暂停")
            }
            .to_owned(),
        ),
        SchedulePage::History => Some(
            tr(
                locale,
                "See what ran, when it ran, and what happened.",
                "查看执行时间、结果和失败原因。",
            )
            .to_owned(),
        ),
        _ => None,
    };
    let page_view = v_flex()
        .w_full()
        .max_w(px(if is_editor { 760.0 } else { 1060.0 }))
        .h_full()
        .min_h_0()
        .px_6()
        .pt_6()
        .pb_4()
        .gap_4()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_3()
                .when(is_editor, |row| {
                    let back_label = if return_to_workspace {
                        tr(locale, "Back", "返回对话")
                    } else {
                        tr(locale, "Schedules", "定时任务")
                    };
                    row.child(
                        action_button(
                            "schedules-up",
                            back_label,
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::ArrowLeft))
                        .on_click(move |_, _, cx| {
                            st_back.update(cx, |s, cx| {
                                s.store.close_schedule_editor();
                                cx.notify();
                            })
                        }),
                    )
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.lg)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title),
                        )
                        .when_some(page_subtitle, |title, subtitle| {
                            title.child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_secondary)
                                    .child(subtitle),
                            )
                        }),
                )
                .when(!is_editor, |row| {
                    row.child(
                        action_button(
                            "sched-notices-menu",
                            tr(locale, "Notices", "提醒"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |ev, window, cx| {
                            let state = st_notices.clone();
                            let mut menu = ContextMenuBuilder::new("schedule-notices").item(
                                "schedule-notice-failures",
                                if failure_notices {
                                    tr(locale, "Turn off failure notices", "关闭失败提醒")
                                } else {
                                    tr(
                                        locale,
                                        "Show failure notices in Desktop",
                                        "开启桌面失败提醒",
                                    )
                                },
                                None,
                                move |_, cx| {
                                    state.update(cx, |s, cx| {
                                        s.store.config.schedule_failure_notices =
                                            !s.store.config.schedule_failure_notices;
                                        s.store.save_config();
                                        cx.notify();
                                    })
                                },
                            );
                            if let Some((project_id, enabled)) = readme_project.clone() {
                                let state = st_notices.clone();
                                menu = menu.item(
                                    "schedule-notice-readme",
                                    if enabled {
                                        tr(
                                            locale,
                                            "Stop watching this project's README",
                                            "停止提醒本项目 README 变更",
                                        )
                                    } else {
                                        tr(
                                            locale,
                                            "Watch this project's README for changes",
                                            "提醒本项目 README 变更",
                                        )
                                    },
                                    None,
                                    move |_, cx| {
                                        state.update(cx, |s, cx| {
                                            s.store.toggle_readme_notice(&project_id);
                                            cx.notify();
                                        })
                                    },
                                );
                            }
                            open_context_menu(&st_notices, ev.position(), menu, window, cx);
                        }),
                    )
                    .child(
                        action_button(
                            "sched-new-manual",
                            tr(locale, "Manual form", "手动表单"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_new_manual.update(cx, |s, cx| {
                                s.store.open_schedule_editor(None);
                                cx.notify();
                            })
                        }),
                    )
                    .child(
                        action_button(
                            "sched-new",
                            tr(locale, "New schedule", "新建定时任务"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Plus))
                        .on_click(move |_, _, cx| {
                            st_new.update(cx, |s, cx| {
                                s.store.start_conversational_schedule_creation();
                                cx.notify();
                            })
                        }),
                    )
                }),
        )
        .when(
            !is_editor || !daemon_online || waiting_receipts > 0,
            |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .when(!is_editor || !daemon_online, |row| {
                            row.child(
                                div()
                                    .id("schedule-execution-owner")
                                    .text_size(palette.fonts.xs)
                                    .text_color(if daemon_configured && !daemon_online {
                                        palette.warning
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(if daemon_online {
                                        tr(
                                            locale,
                                            "Background scheduler connected",
                                            "后台调度已连接",
                                        )
                                    } else if daemon_configured {
                                        tr(locale, "Awaiting daemon connection", "等待后台调度连接")
                                    } else {
                                        tr(locale, "Runs on this desktop", "在此桌面运行")
                                    })
                                    .test_support(),
                            )
                        })
                        .when(waiting_receipts > 0, |row| {
                            row.child(
                        div()
                            .id("schedule-unconfirmed-receipts")
                            .text_size(palette.fonts.xs)
                            .text_color(palette.warning)
                            .child(match locale {
                                Locale::ZhCn => format!("{waiting_receipts} 条结果待后台确认"),
                                Locale::EnUs if waiting_receipts == 1 => {
                                    "1 result awaiting acknowledgement".to_owned()
                                }
                                Locale::EnUs => {
                                    format!("{waiting_receipts} results awaiting acknowledgement")
                                }
                            })
                            .test_support(),
                    )
                        }),
                )
            },
        )
        .when(!is_editor, |col| {
            col.child(schedule_choices(
                "schedule-pages",
                vec![
                    SegmentedOption {
                        id: "schedule-list-tab".into(),
                        label: tr(locale, "Schedules", "定时任务").into(),
                        icon: None,
                    },
                    SegmentedOption {
                        id: "schedule-history-tab".into(),
                        label: tr(locale, "Run history", "运行记录").into(),
                        icon: None,
                    },
                ],
                usize::from(page == SchedulePage::History),
                ControlSize::Compact,
                palette,
                move |index, _, cx| {
                    st_tab.update(cx, |s, cx| {
                        if index == 0 {
                            s.store.open_schedules_page();
                        } else {
                            s.store.open_schedule_history(None);
                        }
                        cx.notify();
                    })
                },
            ))
        })
        .child({
            let body = v_flex()
                .id(ElementId::Name(
                    format!("schedules-content-{page:?}").into(),
                ))
                .w_full()
                .flex_1()
                .min_h_0()
                .child(match page {
                    SchedulePage::Editor => v_flex()
                        .w_full()
                        .max_w(px(640.0))
                        .gap_4()
                        .child(editor)
                        .child(
                            v_flex()
                                .w_full()
                                .pt_3()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(editor_footer),
                        )
                        .into_any_element(),
                    SchedulePage::List => list.into_any_element(),
                    SchedulePage::History => {
                        schedule_history::render_schedule_history(app_state, palette, cx, wide)
                            .into_any_element()
                    }
                });
            if page != SchedulePage::History {
                body.overflow_y_scrollbar().into_any_element()
            } else {
                body.into_any_element()
            }
        });

    v_flex()
        .id("schedules-page")
        .size_full()
        .min_w_0()
        .min_h_0()
        .items_center()
        .bg(palette.bg_canvas)
        .child(page_view)
        .test_support()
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

/// Use native buttons for selection, focus, and keyboard activation.
fn schedule_choices(
    id: &'static str,
    options: Vec<SegmentedOption>,
    selected: usize,
    size: ControlSize,
    palette: &DesktopPalette,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let select = std::rc::Rc::new(on_select);
    h_flex().id(id).items_center().flex_wrap().gap_1().children(
        options.into_iter().enumerate().map(|(index, option)| {
            let select = select.clone();
            action_button(option.id, option.label, ControlTone::Ghost, size, palette)
                .selected(index == selected)
                .on_click(move |_, window, cx| select(index, window, cx))
        }),
    )
}
