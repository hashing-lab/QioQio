use chrono::{Local, TimeZone as _, Utc};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Selectable as _, h_flex, v_flex};
use super::LucideIcon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div,
};

use super::run_status_label;
use crate::domain::{ScheduleRunRecord, ScheduleRunStatus, format_local_timestamp};
use crate::i18n::{Locale, tr};
use crate::state::app_state::ScheduleHistoryFilter;
use crate::state::{AppState, local_tz_offset_secs};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};
use gpui_kit::px;

const RUNS_PER_PAGE: usize = 20;

#[derive(Clone, Copy)]
enum Origin {
    Local,
    Background,
}

impl Origin {
    fn key(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Background => "background",
        }
    }

    fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Local => tr(locale, "Local scheduler", "本地调度"),
            Self::Background => tr(locale, "Background scheduler", "后台调度"),
        }
    }
}

fn executor_label(value: &str, locale: Locale) -> &str {
    match value {
        "desktop" => tr(locale, "Desktop", "桌面客户端"),
        "qioqiod" => tr(locale, "Daemon", "守护进程"),
        "cli" => tr(locale, "CLI", "命令行"),
        other => other,
    }
}

fn exact_time(ms: i64) -> Option<String> {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string())
}

fn duration_label(ms: i64, locale: Locale) -> String {
    if ms < 1_000 {
        return format!("{ms} ms");
    }
    let seconds = ms / 1_000;
    let minutes = seconds / 60;
    let remainder = seconds % 60;
    match (minutes, locale) {
        (0, Locale::ZhCn) => format!("{seconds} 秒"),
        (0, Locale::EnUs) => format!("{seconds} s"),
        (_, Locale::ZhCn) => format!("{minutes} 分 {remainder} 秒"),
        (_, Locale::EnUs) => format!("{minutes} m {remainder} s"),
    }
}

fn filter_options(locale: Locale) -> [(ScheduleHistoryFilter, &'static str, &'static str); 4] {
    [
        (
            ScheduleHistoryFilter::All,
            "sched-filter-all",
            tr(locale, "All", "全部"),
        ),
        (
            ScheduleHistoryFilter::InProgress,
            "sched-filter-active",
            tr(locale, "In progress", "进行中"),
        ),
        (
            ScheduleHistoryFilter::NeedsAttention,
            "sched-filter-attention",
            tr(locale, "Needs attention", "待跟进"),
        ),
        (
            ScheduleHistoryFilter::Succeeded,
            "sched-filter-success",
            tr(locale, "Succeeded", "成功"),
        ),
    ]
}

pub(super) fn render_schedule_history(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
    wide: bool,
) -> impl IntoElement {
    let status_width = px((98.0 * palette.ui_scale).round());
    let time_width = px((162.0 * palette.ui_scale).round());
    let actions_width = px((148.0 * palette.ui_scale).round());
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let scope = store.schedule_history.scope.as_ref();
    let mut records: Vec<_> = store
        .schedule_local_recent_runs
        .iter()
        .map(|record| (record, Origin::Local))
        .chain(
            store
                .visible_daemon_schedule_history()
                .iter()
                .map(|record| (record, Origin::Background)),
        )
        .filter(|(record, _)| scope.is_none_or(|picked| picked.id == record.schedule_id))
        .collect();
    records.sort_by(|(a, _), (b, _)| {
        b.started_at_ms
            .cmp(&a.started_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    let expected_run = store.schedule_history.focus_run_id.as_deref();
    let awaiting_current_run = expected_run.zip(scope).is_some_and(|(run_id, picked)| {
        !records.iter().any(|(record, _)| record.id == run_id)
            && store
                .scheduled_tasks
                .iter()
                .any(|task| task.id == picked.id && task.active_run_id.as_deref() == Some(run_id))
    });
    let has_history = !records.is_empty();
    let filter = store.schedule_history.filter;
    let filters = filter_options(locale).map(|(option, id, label)| {
        let n = records.iter().filter(|(record, _)| option.includes(record.status)).count();
        (option, id, format!("{label}  {n}"))
    });
    records.retain(|(record, _)| filter.includes(record.status));
    let limit = store
        .schedule_history
        .visible_limit
        .unwrap_or(RUNS_PER_PAGE);
    let count = records.len();
    let now = Utc::now().timestamp_millis();
    let tz = local_tz_offset_secs();
    let more_state = app_state.clone();
    let titles: std::collections::HashMap<_, _> = store
        .scheduled_tasks
        .iter()
        .map(|task| (task.id.as_str(), task.title.as_str()))
        .collect();
    let bound_threads: std::collections::HashMap<_, String> = store
        .scheduled_tasks
        .iter()
        .filter_map(|task| {
            let tid = task.thread_id.as_deref()?;
            store
                .threads
                .iter()
                .any(|t| t.id == tid && !t.archived)
                .then(|| (task.id.as_str(), tid.to_owned()))
        })
        .collect();

    v_flex()
        .id("schedule-recent-runs")
        .size_full()
        .min_h_0()
        .gap_3()
        .when_some(scope, |view, picked| {
            let all_state = app_state.clone();
            let title = titles
                .get(picked.id.as_str())
                .copied()
                .filter(|title| !title.trim().is_empty())
                .or((!picked.title.trim().is_empty()).then_some(picked.title.as_str()))
                .unwrap_or(picked.id.as_str());
            view.child(
                h_flex()
                    .id("sched-history-scope")
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.sm)
                            .text_color(palette.text_primary)
                            .child(match locale {
                                Locale::ZhCn => format!("定时任务：{title}"),
                                Locale::EnUs => format!("Schedule: {title}"),
                            }),
                    )
                    .child(
                        action_button(
                            "sched-history-show-all",
                            tr(locale, "All runs", "查看全部记录"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            all_state.update(cx, |s, cx| {
                                s.store.open_schedule_history(None);
                                cx.notify();
                            })
                        }),
                    )
                    .test_support(),
            )
        })
        .when(has_history, |col| {
            col.child(
                h_flex().items_center().flex_wrap().gap_1().children(
                    filters
                        .into_iter()
                        .map(|(option, id, label)| {
                            let state = app_state.clone();
                            action_button(
                                id,
                                label,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(filter == option)
                            .on_click(move |_, _, cx| {
                                state.update(cx, |state, cx| {
                                    let history = &mut state.store.schedule_history;
                                    if history.filter != option {
                                        history.filter = option;
                                        history.selected = None;
                                        history.focus_run_id = None;
                                        history.visible_limit = None;
                                        cx.notify();
                                    }
                                })
                            })
                        }),
                ),
            )
        })
        .child(
            div()
                .id(ElementId::Name(
                    match scope {
                        Some(picked) => format!("sched-history-scroll-{filter:?}-{}", picked.id),
                        None => format!("sched-history-scroll-{filter:?}"),
                    }
                    .into(),
                ))
                .w_full()
                .when(count > 0, gpui_kit::Styled::flex_1)
                .min_h_0()
                .test_support()
                .child(
                    v_flex()
                        .id("sched-history-scroll-inner")
                        .size_full()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .when(wide && count > 0, |table| {
                    table.child(
                        h_flex()
                            .w_full()
                            .px_4()
                            .py_2()
                            .gap_3()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(tr(locale, "Task", "任务")),
                            )
                            .child(
                                div()
                                    .w(status_width)
                                    .flex_shrink_0()
                                    .child(tr(locale, "Outcome", "结果")),
                            )
                            .child(div().w(time_width).flex_shrink_0().child(tr(
                                locale,
                                "Started",
                                "开始时间",
                            )))
                            .child(
                                div()
                                    .w(actions_width)
                                    .flex_shrink_0()
                                    .text_right()
                                    .child(tr(locale, "Actions", "操作")),
                            ),
                    )
                })
                .when(awaiting_current_run, |col| {
                    col.child(
                        div()
                            .id("sched-current-run-awaiting-record")
                            .px_4()
                            .py_3()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                locale,
                                "The current run record isn't available yet.",
                                "本次执行的记录尚未更新。",
                            ))
                            .test_support(),
                    )
                })
                .when(count == 0 && !awaiting_current_run, |col| {
                    col.child(
                        div()
                            .id("sched-history-empty")
                            .p_5()
                            .text_size(palette.fonts.sm)
                            .text_color(palette.text_secondary)
                            .child(if has_history {
                                tr(
                                    locale,
                                    "No runs match this filter.",
                                    "没有符合此筛选条件的记录。",
                                )
                            } else if scope.is_some() {
                                tr(
                                    locale,
                                    "No run records for this schedule.",
                                    "此定时任务没有可用的运行记录。",
                                )
                            } else {
                                tr(locale, "No runs yet.", "还没有运行记录。")
                            })
                            .test_support(),
                    )
                })
                .children(records.into_iter().take(limit).map(|(record, origin)| {
                    let record_key =
                        format!("{}:{}:{}", origin.key(), record.schedule_id, record.id);
                    let title = titles
                        .get(record.schedule_id.as_str())
                        .copied()
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or(record.schedule_id.as_str());
                    let is_current = expected_run == Some(record.id.as_str());
                    let expanded = store.schedule_history.selected.as_deref()
                        == Some(record_key.as_str())
                        || (store.schedule_history.selected.is_none() && is_current);
                    let state = app_state.clone();
                    let review = store.schedule_review(&record.schedule_id, &record.id);
                    let fallback_bound_tid = if review.is_none() {
                        bound_threads.get(record.schedule_id.as_str()).cloned()
                    } else {
                        None
                    };
                    let status_color = match record.status {
                        ScheduleRunStatus::Failed => palette.danger,
                        ScheduleRunStatus::Missed => palette.warning,
                        ScheduleRunStatus::Succeeded => palette.success,
                        ScheduleRunStatus::Running => palette.status_running,
                        _ => palette.text_secondary,
                    };

                    v_flex()
                        .id(ElementId::Name(format!("sched-run-{}", record.id).into()))
                        .w_full()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(title.to_owned()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(if wide {
                                                    origin.label(locale).to_owned()
                                                } else {
                                                    format!(
                                                        "{} · {} · {}",
                                                        run_status_label(record.status, locale),
                                                        format_local_timestamp(
                                                            record.started_at_ms,
                                                            now,
                                                            tz
                                                        ),
                                                        origin.label(locale),
                                                    )
                                                }),
                                        ),
                                )
                                .when(wide, |row| {
                                    row.child(
                                        crate::ui::controls::status_label(
                                            run_status_label(record.status, locale),
                                            status_color,
                                            status_color,
                                            palette,
                                        ).w(status_width).flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .w(time_width)
                                            .flex_shrink_0()
                                            .truncate()
                                            .text_size(palette.fonts.sm)
                                            .text_color(palette.text_secondary)
                                            .child(format_local_timestamp(
                                                record.started_at_ms,
                                                now,
                                                tz,
                                            )),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .justify_end()
                                        .when(wide, |cell| cell.w(actions_width))
                                        .child(
                                            action_button(
                                                format!("sched-run-details-{}", record.id),
                                                if expanded {
                                                    tr(locale, "Collapse", "收起")
                                                } else {
                                                    tr(locale, "Details", "详情")
                                                },
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .icon(Icon::new(if expanded { LucideIcon::ChevronUp } else { LucideIcon::ChevronDown }))
                                            .aria_selected(expanded)
                                            .on_click(
                                                move |_, _, cx| {
                                                    state.update(cx, |state, cx| {
                                                        let history =
                                                            &mut state.store.schedule_history;
                                                        history.focus_run_id = None;
                                                        history.selected = if expanded {
                                                            None
                                                        } else {
                                                            Some(record_key.clone())
                                                        };
                                                        cx.notify();
                                                    })
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .when(expanded, |row| {
                            row.child(render_run_details(record, locale, palette))
                                .when_some(review, |row, link| {
                                    let state = app_state.clone();
                                    let schedule_id = record.schedule_id.clone();
                                    let run_id = record.id.clone();
                                    row.child(
                                        h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(
                                                action_button(
                                                    format!("sched-review-{}", record.id),
                                                    if link.checkpoint.is_some() {
                                                        tr(locale, "Review changes", "查看本次变更")
                                                    } else {
                                                        tr(
                                                            locale,
                                                            "Open run conversation",
                                                            "在对话查看",
                                                        )
                                                    },
                                                    ControlTone::Ghost,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    state.update(cx, |s, cx| {
                                                        s.store.open_schedule_review(
                                                            &schedule_id,
                                                            &run_id,
                                                            None,
                                                        );
                                                        if s.store.right_dock_open
                                                            && s.store.right_dock_tab
                                                                == crate::domain::RightDockTab::Diff
                                                        {
                                                            s.refresh_live_git_diff(cx);
                                                        }
                                                        cx.notify();
                                                    })
                                                }),
                                            )
                                            .children(link.artifacts.iter().enumerate().map(
                                                |(index, path)| {
                                                    let state = app_state.clone();
                                                    let schedule_id = record.schedule_id.clone();
                                                    let run_id = record.id.clone();
                                                    let path = path.clone();
                                                    action_button(
                                                        format!(
                                                            "sched-artifact-{}-{index}",
                                                            record.id
                                                        ),
                                                        path.clone(),
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        state.update(cx, |s, cx| {
                                                            s.store.open_schedule_review(
                                                                &schedule_id,
                                                                &run_id,
                                                                Some(&path),
                                                            );
                                                            cx.notify();
                                                        })
                                                    })
                                                },
                                            )),
                                    )
                                })
                                .when_some(fallback_bound_tid.clone(), |row, target_tid| {
                                    let st_open = app_state.clone();
                                    row.child(
                                        h_flex().items_center().gap_2().child(
                                            action_button(
                                                format!("sched-run-open-thread-{}", record.id),
                                                tr(locale, "Open conversation", "打开对话"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_open.update(cx, |s, cx| {
                                                    s.store.open_schedule_thread(&target_tid);
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                    )
                                })
                        })
                        .test_support()
                }))
                .when(count > limit, |col| {
                    col.child(
                        h_flex().child(
                            action_button(
                                "sched-history-more",
                                tr(locale, "Show more", "显示更多"),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                more_state.update(cx, |s, cx| {
                                    let history = &mut s.store.schedule_history;
                                    let current = history.visible_limit.unwrap_or(RUNS_PER_PAGE);
                                    history.visible_limit =
                                        Some(current.saturating_add(RUNS_PER_PAGE).min(count));
                                    cx.notify();
                                })
                            }),
                        ),
                    )
                }),
                ),
        )
        .test_support()
}

fn render_run_details(
    record: &ScheduleRunRecord,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let duration = record
        .finished_at_ms
        .filter(|finished| *finished >= record.started_at_ms)
        .map(|finished| duration_label(finished.saturating_sub(record.started_at_ms), locale));
    let finished = record.finished_at_ms.and_then(exact_time);
    let executor = (!record.executor.trim().is_empty())
        .then(|| executor_label(&record.executor, locale).to_owned());
    let trigger = match record.trigger_origin {
        Some(qioqio_contract::ScheduleRunOrigin::Manual) => tr(locale, "Run now", "手动触发"),
        Some(qioqio_contract::ScheduleRunOrigin::Timer) => {
            tr(locale, "Scheduled time", "按计划触发")
        }
        _ => tr(locale, "Unknown", "未知"),
    };
    let time_fields = [
        (
            tr(locale, "Started", "开始时间"),
            exact_time(record.started_at_ms),
        ),
        (tr(locale, "Finished", "结束时间"), finished),
        (tr(locale, "Duration", "耗时"), duration),
        (tr(locale, "Executor", "执行方"), executor),
        (tr(locale, "Trigger", "触发方式"), Some(trigger.to_owned())),
    ];
    v_flex()
        .id(ElementId::Name(
            format!("sched-run-detail-{}", record.id).into(),
        ))
        .w_full()
        .my_2()
        .px_3()
        .py_3()
        .gap_3()
        .rounded_md()
        .bg(palette.bg_sidebar)
        .child(
            h_flex()
                .flex_wrap()
                .gap_4()
                .children(time_fields.into_iter().filter_map(|(label, value)| {
                    Some(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_primary)
                                    .child(value?),
                            ),
                    )
                })),
        )
        .when_some(
            record.error.as_ref().filter(|text| !text.trim().is_empty()),
            |body, error| {
                body.child(
                    v_flex()
                        .id("sched-run-error")
                        .gap_1()
                        .child(
                            h_flex().w_full().items_center().justify_between()
                                .child(div().text_size(palette.fonts.xs).text_color(palette.danger)
                                    .child(tr(locale, "Error", "错误原因")))
                                .child(crate::ui::controls::QuietCopyIcon::new(
                                    format!("sched-copy-error-{}", record.id), error.to_owned(),
                                    tr(locale, "Copy error", "复制错误"), palette)),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .text_color(palette.text_primary)
                                .child(error.to_owned()),
                        )
                        .test_support(),
                )
            },
        )
        .when_some(
            record
                .summary
                .as_ref()
                .filter(|text| !text.trim().is_empty()),
            |body, summary| {
                body.child(
                    v_flex()
                        .id("sched-run-summary")
                        .gap_1()
                        .child(
                            h_flex().w_full().items_center().justify_between()
                                .child(div().text_size(palette.fonts.xs).text_color(palette.text_secondary)
                                    .child(tr(locale, "Run summary", "运行摘要")))
                                .child(crate::ui::controls::QuietCopyIcon::new(
                                    format!("sched-copy-summary-{}", record.id), summary.to_owned(),
                                    tr(locale, "Copy summary", "复制摘要"), palette)),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .text_color(palette.text_primary)
                                .child(summary.to_owned()),
                        )
                        .test_support(),
                )
            },
        )
        .test_support()
}
