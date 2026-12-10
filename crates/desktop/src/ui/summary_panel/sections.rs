//! 摘要面板结构化子分区：当前任务、Schedule、下一步计划、里程碑。
//!
//! 仅在分区存在真实数据（或用户正在内联新增）时由父模块渲染；无内部滚动，
//! 多条目分区支持整节折叠/展开以及超出条目手风琴式展开/收起。

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{
    MilestoneStatus, ScheduleRunStatus, ThreadSummarySnapshot, format_countdown_label,
    format_schedule_trigger_label,
};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, SummaryQuickAddTarget, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::controls::inline_label;
use crate::ui::motion;

use super::SummaryRowBudget;

fn static_section_header_row(
    icon: LucideIcon,
    title: &'static str,
    meta: Option<String>,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .px_1p5()
        .items_center()
        .gap_1p5()
        .child(
            Icon::new(icon)
                .size(palette.icon(12.5))
                .text_color(palette.text_muted),
        )
        .child(
            inline_label(title, palette.fonts.micro, palette)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_secondary),
        )
        .when_some(meta, |row, m| {
            row.child(
                div()
                    .px_1p5()
                    .py(px(1.0))
                    .rounded_full()
                    .bg(palette.bg_row_hover)
                    .child(
                        inline_label(m, palette.fonts.micro, palette)
                            .text_color(palette.text_muted),
                    ),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn collapsible_section_header_row(
    toggle_id: &'static str,
    section: SummarySectionKind,
    collapsed: bool,
    icon: LucideIcon,
    title: &'static str,
    meta: Option<String>,
    trailing: Option<AnyElement>,
    app_state: &Entity<AppState>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_toggle = app_state.clone();
    let tip = if collapsed {
        tr(locale, "Expand section", "展开此分组")
    } else {
        tr(locale, "Collapse section", "折叠此分组")
    };

    h_flex()
        .w_full()
        .min_w_0()
        .px_1()
        .items_center()
        .justify_between()
        .gap_1()
        .child(
            h_flex()
                .id(toggle_id)
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .px_1()
                .py_0p5()
                .rounded_sm()
                .items_center()
                .gap_1p5()
                .hover(|s| s.bg(palette.bg_row_hover))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_click(move |_, _, cx| {
                    st_toggle.update(cx, |s, cx| {
                        s.store.summary_expand.toggle_section_collapsed(section);
                        cx.notify();
                    });
                })
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(palette.icon(11.5))
                    .text_color(palette.text_muted),
                )
                .child(
                    Icon::new(icon)
                        .size(palette.icon(12.5))
                        .text_color(palette.text_muted),
                )
                .child(
                    inline_label(title, palette.fonts.micro, palette)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary),
                )
                .when_some(meta, |row, m| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_full()
                            .bg(palette.bg_row_hover)
                            .child(
                                inline_label(m, palette.fonts.micro, palette)
                                    .text_color(palette.text_muted),
                            ),
                    )
                })
                .test_support(),
        )
        .when_some(trailing, gpui_kit::ParentElement::child)
        .into_any_element()
}

pub(super) fn render_current_task_section(
    app_state: &Entity<AppState>,
    snap: &ThreadSummarySnapshot,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let Some(ref cur) = snap.current_task else {
        return div().into_any_element();
    };
    let badge = if snap.is_working {
        Some(tr(locale, "Live", "进行中").to_owned())
    } else if snap.tasks_total > 0 {
        Some(format!("{}/{}", snap.tasks_done, snap.tasks_total))
    } else {
        None
    };

    let editable_id = cur.editable_task_id.clone();
    let st_done = app_state.clone();
    let done_tip = tr(locale, "Mark task complete", "标记为已完成");

    v_flex()
        .id("summary-sec-task")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(static_section_header_row(
            LucideIcon::Activity,
            tr(locale, "Current Task", "当前任务"),
            badge,
            palette,
        ))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .px_2()
                .py_1p5()
                .gap_2()
                .items_start()
                .rounded_md()
                .bg(if cur.is_live {
                    palette.accent_soft.opacity(0.65)
                } else {
                    palette.bg_row_hover.opacity(0.65)
                })
                .child(
                    div()
                        .mt(px(4.0))
                        .flex_shrink_0()
                        .size(px(7.0))
                        .rounded_full()
                        .bg(if cur.is_live {
                            palette.status_running
                        } else {
                            palette.accent
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(cur.title.clone()),
                        )
                        .when_some(cur.subtitle.clone(), |col, sub| {
                            col.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(sub),
                            )
                        }),
                )
                .when_some(editable_id, |row, tid| {
                    row.child(
                        h_flex()
                            .id(ElementId::Name(format!("sum-cur-done-{tid}").into()))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .size(px(20.0))
                            .rounded_sm()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette.bg_row_active))
                            .tooltip(move |window, cx| Tooltip::new(done_tip).build(window, cx))
                            .on_click(move |_, _, cx| {
                                st_done.update(cx, |s, cx| {
                                    s.store.toggle_task_status(&tid);
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(LucideIcon::Check)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.success),
                            )
                            .test_support(),
                    )
                }),
        )
        .test_support()
        .into_any_element()
}

pub(super) fn render_schedule_section(
    app_state: &Entity<AppState>,
    snap: &ThreadSummarySnapshot,
    budget: SummaryRowBudget,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let collapsed = store.summary_expand.schedules_collapsed;
    let expanded = store.summary_expand.schedules_expanded;
    let now_ms = Utc::now().timestamp_millis();
    let st_add = app_state.clone();
    let add_tip = tr(locale, "Create or manage schedules", "新建或管理定时计划");
    let count_badge = Some(if snap.enabled_schedule_count == snap.schedules.len() {
        snap.schedules.len().to_string()
    } else {
        format!("{}/{}", snap.enabled_schedule_count, snap.schedules.len())
    });

    let add_btn = h_flex()
        .id("summary-schedule-add")
        .cursor_pointer()
        .size(px(20.0))
        .rounded_sm()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(add_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st_add.update(cx, |s, cx| {
                s.store.open_schedule_modal(None);
                s.refresh_schedules_from_daemon(cx);
                cx.notify();
            });
        })
        .child(
            Icon::new(LucideIcon::Plus)
                .size(palette.icon(12.5))
                .text_color(palette.text_muted),
        )
        .test_support()
        .into_any_element();

    let mut sec = v_flex()
        .id("summary-sec-schedule")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(collapsible_section_header_row(
            "summary-sec-schedule-toggle",
            SummarySectionKind::Schedule,
            collapsed,
            LucideIcon::CalendarClock,
            tr(locale, "Schedule", "定时计划"),
            count_badge,
            Some(add_btn),
            app_state,
            locale,
            palette,
        ));

    if !collapsed {
        let total = snap.schedules.len();
        let limit = if expanded {
            budget.expanded_limit.min(total)
        } else {
            budget.preview_limit.min(total)
        };
        let mut list = v_flex().w_full().min_w_0().gap_0p5();
        for sched in snap.schedules.iter().take(limit) {
            let sid_edit = sched.id.clone();
            let sid_toggle = sched.id.clone();
            let sid_run = sched.id.clone();
            let st_edit = app_state.clone();
            let st_toggle = app_state.clone();
            let st_run = app_state.clone();
            let trigger_str = format_schedule_trigger_label(
                &sched.trigger,
                now_ms,
                sched.tz_offset_secs,
                locale,
            );
            let runs_suffix = match (sched.run_count, sched.max_runs) {
                (c, Some(max)) => format!(" · {c}/{max}"),
                (c, None) if c > 0 => format!(" · #{c}"),
                _ => String::new(),
            };
            let meta_line = if sched.enabled {
                if let Some(next_ms) = sched.next_run_at_ms {
                    format!(
                        "{trigger_str} · {}{runs_suffix}",
                        format_countdown_label(now_ms, next_ms, locale)
                    )
                } else {
                    format!("{trigger_str}{runs_suffix}")
                }
            } else {
                format!(
                    "{trigger_str} · {}{runs_suffix}",
                    tr(locale, "Paused", "已暂停")
                )
            };
            let status_color = match sched.last_status {
                ScheduleRunStatus::Running => palette.status_running,
                ScheduleRunStatus::Failed => palette.danger,
                ScheduleRunStatus::Missed | ScheduleRunStatus::Queued => palette.warning,
                ScheduleRunStatus::Succeeded => palette.success,
                ScheduleRunStatus::Idle => {
                    if sched.enabled {
                        palette.accent
                    } else {
                        palette.text_muted
                    }
                }
            };
            let toggle_icon = if sched.enabled {
                LucideIcon::Pause
            } else {
                LucideIcon::Play
            };
            let toggle_tip = if sched.enabled {
                tr(locale, "Pause schedule", "暂停定时任务")
            } else {
                tr(locale, "Resume schedule", "恢复定时任务")
            };
            let run_tip = tr(locale, "Run now", "立即执行");

            list = list.child(
                h_flex()
                    .id(ElementId::Name(format!("sum-sched-{}", sched.id).into()))
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("sum-sched-open-{}", sched.id).into()))
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .items_center()
                            .gap_1p5()
                            .on_click(move |_, _, cx| {
                                st_edit.update(cx, |s, cx| {
                                    s.store.open_schedule_modal(Some(sid_edit.clone()));
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(status_color),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(if sched.enabled {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(sched.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(meta_line),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("sum-sched-toggle-{}", sched.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .size(px(20.0))
                                    .rounded_sm()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_row_active))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(toggle_tip).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_toggle.update(cx, |s, cx| {
                                            s.toggle_schedule_enabled_live(sid_toggle.clone(), cx);
                                        });
                                    })
                                    .child(
                                        Icon::new(toggle_icon)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_secondary),
                                    )
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("sum-sched-run-{}", sched.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .size(px(20.0))
                                    .rounded_sm()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_row_active))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(run_tip).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_run.update(cx, |s, cx| {
                                            s.run_schedule_now_live(sid_run.clone(), cx);
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::RefreshCw)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    )
                    .test_support(),
            );
        }

        if total > budget.preview_limit {
            let st_more = app_state.clone();
            let hidden_count = total.saturating_sub(budget.preview_limit);
            let still_capped = expanded && total > limit;
            let st_modal = app_state.clone();
            list = list.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_0p5()
                    .child(
                        div()
                            .id("sum-sched-expand-toggle")
                            .cursor_pointer()
                            .rounded_sm()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.accent)
                            .hover(gpui_kit::Styled::underline)
                            .on_click(move |_, _, cx| {
                                st_more.update(cx, |s, cx| {
                                    s.store
                                        .summary_expand
                                        .toggle_section_expanded(SummarySectionKind::Schedule);
                                    cx.notify();
                                });
                            })
                            .child(if expanded {
                                tr(locale, "Collapse", "收起").to_owned()
                            } else {
                                match locale {
                                    Locale::EnUs => format!("Expand {hidden_count} more"),
                                    Locale::ZhCn => format!("展开其余 {hidden_count} 项"),
                                }
                            })
                            .test_support(),
                    )
                    .when(still_capped, |row| {
                        let extra = total - limit;
                        row.child(
                            div()
                                .id("sum-sched-open-all")
                                .cursor_pointer()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .hover(|s| s.text_color(palette.accent))
                                .on_click(move |_, _, cx| {
                                    st_modal.update(cx, |s, cx| {
                                        s.store.open_schedule_modal(None);
                                        cx.notify();
                                    });
                                })
                                .child(match locale {
                                    Locale::EnUs => format!("+{extra} in modal →"),
                                    Locale::ZhCn => format!("其余 {extra} 项管理 →"),
                                }),
                        )
                    }),
            );
        }

        sec = sec.child(motion::animate_expand_reveal(
            list,
            ElementId::Name(format!("anim-sum-sched-body-{expanded}").into()),
        ));
    }

    sec.test_support().into_any_element()
}

pub(super) fn render_next_steps_section(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    snap: &ThreadSummarySnapshot,
    budget: SummaryRowBudget,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let collapsed = store.summary_expand.next_steps_collapsed;
    let expanded = store.summary_expand.next_steps_expanded;
    let adding_task = store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Task);
    let st_add = app_state.clone();
    let add_tip = tr(locale, "Add next step", "新增下一步计划");
    let count_badge = (!snap.next_steps.is_empty()).then(|| snap.next_steps.len().to_string());

    let add_btn = h_flex()
        .id("summary-task-add")
        .cursor_pointer()
        .size(px(20.0))
        .rounded_sm()
        .items_center()
        .justify_center()
        .bg(if adding_task {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(add_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st_add.update(cx, |s, cx| {
                if s.store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Task) {
                    s.store.summary_expand.quick_add_target = None;
                } else {
                    s.store.summary_expand.next_steps_collapsed = false;
                    s.store.summary_expand.quick_add_target = Some(SummaryQuickAddTarget::Task);
                }
                cx.notify();
            });
        })
        .child(
            Icon::new(LucideIcon::Plus)
                .size(palette.icon(12.5))
                .text_color(palette.text_muted),
        )
        .test_support()
        .into_any_element();

    let mut sec = v_flex()
        .id("summary-sec-next")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(collapsible_section_header_row(
            "summary-sec-next-toggle",
            SummarySectionKind::NextSteps,
            collapsed,
            LucideIcon::ListTodo,
            tr(locale, "Next Steps", "下一步计划"),
            count_badge,
            Some(add_btn),
            app_state,
            locale,
            palette,
        ));

    if !collapsed {
        let mut body = v_flex().w_full().min_w_0().gap_0p5();

        if adding_task {
            body = body.child(render_inline_quick_add(
                app_state,
                quick_add_input,
                SummaryQuickAddTarget::Task,
                locale,
                palette,
            ));
        }

        let total = snap.next_steps.len();
        let limit = if expanded {
            budget.expanded_limit.min(total)
        } else {
            budget.preview_limit.min(total)
        };
        for step in snap.next_steps.iter().take(limit) {
            let editable_id = step.editable_task_id.clone();
            let editable_promote = step.editable_task_id.clone();
            let st_toggle = app_state.clone();
            let st_prom = app_state.clone();
            let prom_tip = tr(locale, "Set as current task", "设为当前任务");

            body = body.child(
                h_flex()
                    .id(ElementId::Name(format!("sum-next-{}", step.id).into()))
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("sum-next-toggle-{}", step.id).into()))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .when(editable_id.is_some(), gpui_kit::Styled::cursor_pointer)
                            .on_click(move |_, _, cx| {
                                if let Some(ref tid) = editable_id {
                                    st_toggle.update(cx, |s, cx| {
                                        s.store.toggle_task_status(tid);
                                        cx.notify();
                                    });
                                }
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(12.0))
                                    .rounded(px(3.5))
                                    .border_1()
                                    .border_color(if step.is_queued_message {
                                        palette.accent
                                    } else {
                                        palette.border
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_primary)
                                    .child(step.title.clone()),
                            ),
                    )
                    .when_some(editable_promote, |row, tid| {
                        row.child(
                            h_flex()
                                .id(ElementId::Name(format!("sum-next-prom-{tid}").into()))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(18.0))
                                .rounded_sm()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_active))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(prom_tip).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    st_prom.update(cx, |s, cx| {
                                        s.store.promote_task_to_current(&tid);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Play)
                                        .size(palette.icon(10.0))
                                        .text_color(palette.text_muted),
                                ),
                        )
                    })
                    .test_support(),
            );
        }

        if total > budget.preview_limit {
            let st_more = app_state.clone();
            let hidden_count = total.saturating_sub(budget.preview_limit);
            let extra_capped = expanded.then(|| total.saturating_sub(limit)).filter(|&n| n > 0);
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_0p5()
                    .child(
                        div()
                            .id("sum-next-expand-toggle")
                            .cursor_pointer()
                            .rounded_sm()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.accent)
                            .hover(gpui_kit::Styled::underline)
                            .on_click(move |_, _, cx| {
                                st_more.update(cx, |s, cx| {
                                    s.store
                                        .summary_expand
                                        .toggle_section_expanded(SummarySectionKind::NextSteps);
                                    cx.notify();
                                });
                            })
                            .child(if expanded {
                                tr(locale, "Collapse", "收起").to_owned()
                            } else {
                                match locale {
                                    Locale::EnUs => format!("Expand {hidden_count} more"),
                                    Locale::ZhCn => format!("展开其余 {hidden_count} 项"),
                                }
                            })
                            .test_support(),
                    )
                    .when_some(extra_capped, |row, rem| {
                        row.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => format!("+{rem} more"),
                                    Locale::ZhCn => format!("还有 {rem} 项"),
                                }),
                        )
                    }),
            );
        }

        sec = sec.child(motion::animate_expand_reveal(
            body,
            ElementId::Name(format!("anim-sum-next-body-{expanded}").into()),
        ));
    }

    sec.test_support().into_any_element()
}

pub(super) fn render_milestones_section(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    snap: &ThreadSummarySnapshot,
    budget: SummaryRowBudget,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let collapsed = store.summary_expand.milestones_collapsed;
    let expanded = store.summary_expand.milestones_expanded;
    let adding_ms =
        store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Milestone);
    let st_add = app_state.clone();
    let add_tip = tr(locale, "Add milestone", "新增里程碑");
    let count_badge = (snap.milestones_total > 0)
        .then(|| format!("{}/{}", snap.milestones_reached, snap.milestones_total));

    let add_btn = h_flex()
        .id("summary-milestone-add")
        .cursor_pointer()
        .size(px(20.0))
        .rounded_sm()
        .items_center()
        .justify_center()
        .bg(if adding_ms {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(add_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st_add.update(cx, |s, cx| {
                if s.store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Milestone)
                {
                    s.store.summary_expand.quick_add_target = None;
                } else {
                    s.store.summary_expand.milestones_collapsed = false;
                    s.store.summary_expand.quick_add_target =
                        Some(SummaryQuickAddTarget::Milestone);
                }
                cx.notify();
            });
        })
        .child(
            Icon::new(LucideIcon::Plus)
                .size(palette.icon(12.5))
                .text_color(palette.text_muted),
        )
        .test_support()
        .into_any_element();

    let mut sec = v_flex()
        .id("summary-sec-milestones")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(collapsible_section_header_row(
            "summary-sec-milestones-toggle",
            SummarySectionKind::Milestones,
            collapsed,
            LucideIcon::Milestone,
            tr(locale, "Milestones", "里程碑"),
            count_badge,
            Some(add_btn),
            app_state,
            locale,
            palette,
        ));

    if !collapsed {
        let mut body = v_flex().w_full().min_w_0().gap_1();

        if adding_ms {
            body = body.child(render_inline_quick_add(
                app_state,
                quick_add_input,
                SummaryQuickAddTarget::Milestone,
                locale,
                palette,
            ));
        }

        if snap.milestones_total > 0 {
            let ratio =
                (snap.milestones_reached as f32 / snap.milestones_total as f32).clamp(0.0, 1.0);
            body = body.child(
                div().w_full().px_2().child(
                    div()
                        .w_full()
                        .h(px(3.0))
                        .rounded_full()
                        .bg(palette.border_subtle)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(if snap.milestones_reached == snap.milestones_total {
                                    palette.success
                                } else {
                                    palette.accent
                                })
                                .w(gpui_kit::relative(ratio.max(0.04))),
                        ),
                ),
            );
        }

        let total = snap.milestones.len();
        let limit = if expanded {
            budget.expanded_limit.min(total)
        } else {
            budget.preview_limit.min(total)
        };
        for ms in snap.milestones.iter().take(limit) {
            let editable_id = ms.editable_milestone_id.clone();
            let st_cyc = app_state.clone();
            let status_icon: AnyElement = match ms.status {
                MilestoneStatus::Reached => Icon::new(LucideIcon::CircleCheck)
                    .size(palette.icon(13.0))
                    .text_color(palette.success)
                    .into_any_element(),
                MilestoneStatus::Active => div()
                    .size(px(11.0))
                    .rounded_full()
                    .border_2()
                    .border_color(palette.accent)
                    .into_any_element(),
                MilestoneStatus::Planned => div()
                    .size(px(11.0))
                    .rounded_full()
                    .border_1()
                    .border_color(palette.border)
                    .into_any_element(),
            };
            body = body.child(
                h_flex()
                    .id(ElementId::Name(format!("sum-ms-{}", ms.id).into()))
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .when(editable_id.is_some(), |r| {
                        r.cursor_pointer().hover(|s| s.bg(palette.bg_row_hover))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(ref mid) = editable_id {
                            st_cyc.update(cx, |s, cx| {
                                s.store.cycle_milestone_status(mid);
                                cx.notify();
                            });
                        }
                    })
                    .child(div().flex_shrink_0().child(status_icon))
                    .child(
                        inline_label(ms.title.clone(), palette.fonts.xs, palette)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if ms.status == MilestoneStatus::Reached {
                                palette.text_secondary
                            } else {
                                palette.text_primary
                            }),
                    )
                    .child(
                        inline_label(ms.status.label_for(locale), palette.fonts.micro, palette)
                            .flex_shrink_0()
                            .text_color(palette.text_muted),
                    )
                    .test_support(),
            );
        }

        if total > budget.preview_limit {
            let st_more = app_state.clone();
            let hidden_count = total.saturating_sub(budget.preview_limit);
            let extra_capped = expanded.then(|| total.saturating_sub(limit)).filter(|&n| n > 0);
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_0p5()
                    .child(
                        div()
                            .id("sum-ms-expand-toggle")
                            .cursor_pointer()
                            .rounded_sm()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.accent)
                            .hover(gpui_kit::Styled::underline)
                            .on_click(move |_, _, cx| {
                                st_more.update(cx, |s, cx| {
                                    s.store
                                        .summary_expand
                                        .toggle_section_expanded(SummarySectionKind::Milestones);
                                    cx.notify();
                                });
                            })
                            .child(if expanded {
                                tr(locale, "Collapse", "收起").to_owned()
                            } else {
                                match locale {
                                    Locale::EnUs => format!("Expand {hidden_count} more"),
                                    Locale::ZhCn => format!("展开其余 {hidden_count} 项"),
                                }
                            })
                            .test_support(),
                    )
                    .when_some(extra_capped, |row, rem| {
                        row.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => format!("+{rem} more"),
                                    Locale::ZhCn => format!("还有 {rem} 项"),
                                }),
                        )
                    }),
            );
        }

        sec = sec.child(motion::animate_expand_reveal(
            body,
            ElementId::Name(format!("anim-sum-ms-body-{expanded}").into()),
        ));
    }

    sec.test_support().into_any_element()
}

fn render_inline_quick_add(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    target: SummaryQuickAddTarget,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_ok = app_state.clone();
    let inp_ok = quick_add_input.clone();
    let anim_name = match target {
        SummaryQuickAddTarget::Task => "anim-sum-qadd-task",
        SummaryQuickAddTarget::Milestone => "anim-sum-qadd-ms",
    };

    motion::animate_expand_reveal(
        h_flex()
            .w_full()
            .min_w_0()
            .px_1p5()
            .py_1()
            .gap_1()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(quick_add_input).cleanable(false)),
            )
            .child(
                h_flex()
                    .id("summary-quick-add-confirm")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .size(palette.controls.compact_h)
                    .rounded_md()
                    .bg(palette.accent)
                    .items_center()
                    .justify_center()
                    .tooltip(move |window, cx| {
                        Tooltip::new(tr(locale, "Add (Enter)", "确认新增 (Enter)"))
                            .build(window, cx)
                    })
                    .on_click(move |_, window, cx| {
                        let val = inp_ok.read(cx).value().to_string();
                        if !val.trim().is_empty() {
                            st_ok.update(cx, |s, cx| {
                                match target {
                                    SummaryQuickAddTarget::Task => {
                                        s.store.add_user_task(&val);
                                    }
                                    SummaryQuickAddTarget::Milestone => {
                                        s.store.add_milestone(&val);
                                    }
                                }
                                s.store.summary_expand.quick_add_target = None;
                                cx.notify();
                            });
                            inp_ok.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    })
                    .child(
                        Icon::new(LucideIcon::Check)
                            .size(palette.icon(13.0))
                            .text_color(palette.on_accent),
                    )
                    .test_support(),
            ),
        anim_name,
    )
    .into_any_element()
}
