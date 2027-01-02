//! The switch controls future scheduling. The outcome always describes the last attempt.
use super::*;
use gpui_kit::StatefulInteractiveElement as _;

pub(super) fn render(
    app: &Entity<AppState>,
    p: &DesktopPalette,
    wide: bool,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let now = Utc::now().timestamp_millis();
    let history: std::collections::HashSet<_> = store
        .schedule_local_recent_runs
        .iter()
        .chain(store.visible_daemon_schedule_history())
        .map(|r| r.schedule_id.as_str())
        .collect();
    let mut plans = v_flex().id("schedule-plans").flex_1().min_h_0().w_full();
    if store.scheduled_tasks.is_empty() {
        return plans
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(LucideIcon::Clock)
                    .size(p.icon(30.))
                    .text_color(p.text_muted),
            )
            .child(
                div()
                    .text_size(p.fonts.body)
                    .text_color(p.text_primary)
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr(l, "No schedules yet", "还没有定时任务")),
            )
            .child(
                div()
                    .text_size(p.fonts.sm)
                    .text_color(p.text_secondary)
                    .child(tr(
                        l,
                        "Create a task or describe it in chat.",
                        "新建任务，或在对话中描述要定期做的事。",
                    )),
            )
            .test_support()
            .into_any_element();
    }
    if wide {
        plans = plans.child(
            h_flex()
                .id("schedule-plan-columns")
                .w_full()
                .gap_3()
                .items_center()
                .px_3()
                .py_2()
                .flex_shrink_0()
                .text_size(p.fonts.xs)
                .text_color(p.text_muted)
                .border_b_1()
                .border_color(p.border_subtle)
                .child(div().w(px(50.)).child(tr(l, "On", "启用")))
                .child(div().flex_1().child(tr(l, "Task", "任务")))
                .child(div().w(px(158.)).child(tr(l, "Next run", "下次执行")))
                .child(div().w(px(138.)).child(tr(l, "Last result", "最近结果")))
                .child(
                    div()
                        .w(px(168.))
                        .text_right()
                        .pr_2()
                        .child(tr(l, "Actions", "操作")),
                )
                .test_support(),
        );
    }
    plans
        .child(
            v_flex()
                .id("sched-plans-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .children(store.scheduled_tasks.iter().map(|task| {
                    let row = PlanRow {
                        app,
                        p,
                        l,
                        task,
                        now,
                        wide,
                        has_history: history.contains(task.id.as_str()),
                        mutating: store.schedule_mutations_in_flight.contains(&task.id),
                        pending_sync: store.offline_dirty_schedule_ids.contains(&task.id),
                        thread: store
                            .bound_thread_title_for_schedule(task)
                            .zip(task.thread_id.clone())
                            .filter(|_| {
                                task.effective_session_mode() == ScheduleSessionMode::ReuseThread
                            }),
                    };
                    row.render()
                })),
        )
        .test_support()
        .into_any_element()
}

struct PlanRow<'a> {
    app: &'a Entity<AppState>,
    p: &'a DesktopPalette,
    l: Locale,
    task: &'a ScheduledTask,
    now: i64,
    wide: bool,
    has_history: bool,
    mutating: bool,
    pending_sync: bool,
    thread: Option<(String, String)>,
}
impl PlanRow<'_> {
    fn render(&self) -> AnyElement {
        let Self {
            app,
            p,
            l,
            task,
            wide,
            ..
        } = *self;
        let toggle = app.clone();
        let id = task.id.clone();
        let title = task.title.clone();
        let tip = if task.enabled {
            tr(l, "Pause", "暂停")
        } else {
            tr(l, "Resume", "恢复")
        };
        let expr = format_schedule_trigger_label(&task.trigger, self.now, task.tz_offset_secs, l);
        let target = match (&self.thread, task.effective_session_mode()) {
            (Some((title, _)), _) => title.as_str(),
            (None, ScheduleSessionMode::NewThreadEachRun) => {
                tr(l, "New chat each run", "每次新建对话")
            }
            _ => tr(l, "No linked chat", "未绑定对话"),
        };
        let next = if !task.enabled {
            tr(l, "Paused", "已暂停").to_owned()
        } else if let Some(ms) = task.next_run_at_ms {
            format_countdown_label(self.now, ms, l)
        } else {
            tr(l, "No upcoming run", "暂无安排").to_owned()
        };
        let edit = app.clone();
        let eid = id.clone();
        h_flex()
            .id(ElementId::Name(format!("sched-row-{id}").into()))
            .w_full()
            .flex_shrink_0()
            .items_center()
            .px_3()
            .py_4()
            .gap_3()
            .border_b_1()
            .border_color(p.border_subtle)
            .hover(|s| s.bg(p.bg_row_hover))
            .child(
                div().w(px(50.)).flex_shrink_0().child(
                    Switch::new(format!("sched-toggle-{id}"))
                        .checked(task.enabled)
                        .disabled(self.mutating)
                        .accessibility_label(format!("{tip} {title}"))
                        .tooltip(tip)
                        .on_change(move |checked, _, cx| {
                            toggle.update(cx, |s, cx| {
                                if s.store
                                    .scheduled_tasks
                                    .iter()
                                    .any(|t| t.id == id && t.enabled != *checked)
                                {
                                    s.toggle_schedule_enabled_live(id.clone(), cx)
                                }
                            })
                        }),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .id(ElementId::Name(format!("sched-title-{eid}").into()))
                            .w_full()
                            .truncate()
                            .text_size(p.fonts.body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .cursor_pointer()
                            .hover(gpui_kit::Styled::underline)
                            .aria_label(format!("{} {title}", tr(l, "Edit", "编辑")))
                            .on_click(move |_, _, cx| {
                                edit.update(cx, |s, cx| {
                                    s.store.open_schedule_editor(Some(eid.clone()));
                                    cx.notify();
                                })
                            })
                            .child(title)
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(p.fonts.xs)
                                    .text_color(p.text_secondary)
                                    .child(format!("{expr}  ·  {target}")),
                            )
                            .when(self.pending_sync, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(p.fonts.micro)
                                        .text_color(p.warning)
                                        .child(tr(l, "Pending sync", "待同步")),
                                )
                            }),
                    )
                    .when(!wide, |col| {
                        col.child(
                            h_flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .text_size(p.fonts.xs)
                                        .text_color(p.text_muted)
                                        .child(next.clone()),
                                )
                                .child(self.outcome()),
                        )
                    }),
            )
            .when(wide, |row| {
                row.child(
                    v_flex()
                        .w(px(158.))
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .truncate()
                                .text_size(p.fonts.sm)
                                .text_color(if task.enabled {
                                    p.text_primary
                                } else {
                                    p.text_muted
                                })
                                .child(next),
                        )
                        .when_some(task.next_run_at_ms.filter(|_| task.enabled), |c, at| {
                            c.child(self.time(at))
                        }),
                )
                .child(
                    v_flex()
                        .w(px(138.))
                        .flex_shrink_0()
                        .gap_1()
                        .items_start()
                        .child(self.outcome())
                        .when_some(task.last_run_at_ms, |c, at| c.child(self.time(at))),
                )
            })
            .child(self.actions())
            .test_support()
            .into_any_element()
    }

    fn time(&self, at: i64) -> impl IntoElement + use<> {
        div()
            .truncate()
            .text_size(self.p.fonts.micro)
            .text_color(self.p.text_muted)
            .child(format_local_timestamp(at, self.now, local_tz_offset_secs()))
    }

    fn outcome(&self) -> AnyElement {
        let Self {
            app, p, l, task, ..
        } = *self;
        let error = task
            .last_error
            .as_ref()
            .is_some_and(|e| !e.trim().is_empty());
        let (text, color) = match task.last_status {
            ScheduleRunStatus::Idle if error => (tr(l, "Check error", "查看异常"), p.danger),
            ScheduleRunStatus::Idle => (tr(l, "Not run yet", "尚未运行"), p.text_muted),
            status => (
                run_status_label(status, l),
                match status {
                    ScheduleRunStatus::Succeeded => p.success,
                    ScheduleRunStatus::Failed => p.danger,
                    ScheduleRunStatus::Running => p.status_running,
                    _ => p.warning,
                },
            ),
        };
        let status = crate::ui::controls::status_label(text, color, color, p);
        if !error {
            return status.into_any_element();
        }
        let state = app.clone();
        let palette = *p;
        let id = task.id.clone();
        crate::ui::controls::control_button(
            format!("sched-error-{id}"),
            ControlTone::Ghost,
            ControlSize::Compact,
            p,
        )
        .accessibility_label(tr(l, "View error", "查看错误详情"))
        .tooltip(tr(l, "View error", "查看错误详情"))
        .px_0()
        .child(status)
        .child(
            Icon::new(LucideIcon::ChevronRight)
                .size(p.controls.icon_sm)
                .text_color(p.text_muted),
        )
        .on_click(move |_, w, cx| {
            actions::show_dialog(&state, &id, actions::Intent::Error, palette, w, cx)
        })
        .into_any_element()
    }

    fn actions(&self) -> AnyElement {
        let Self {
            app, p, l, task, ..
        } = *self;
        let id = task.id.clone();
        let scope = ScheduleHistoryScope {
            id: id.clone(),
            title: task.title.clone(),
        };
        let history = app.clone();
        let run = app.clone();
        let palette = *p;
        let chat = app.clone();
        let label = tr(l, "Run now", "立即运行");
        let busy = actions::busy(task);
        h_flex()
            .items_center()
            .gap_1()
            .justify_end()
            .flex_shrink_0()
            .when(self.wide, |row| row.w(px(168.)))
            .when_some(self.thread.clone(), |row, (_, tid)| {
                row.child(
                    icon_button(
                        format!("sched-row-open-thread-{id}"),
                        LucideIcon::MessageSquare,
                        ControlSize::Default,
                        p,
                    )
                    .accessibility_label(tr(l, "Open chat", "打开对话"))
                    .tooltip(tr(l, "Open chat", "打开对话"))
                    .on_click(move |_, _, cx| {
                        chat.update(cx, |s, cx| {
                            s.store.open_schedule_thread(&tid);
                            cx.notify();
                        })
                    }),
                )
            })
            .when(self.has_history, |row| {
                row.child(
                    icon_button(
                        format!("sched-row-history-{id}"),
                        LucideIcon::Clock,
                        ControlSize::Default,
                        p,
                    )
                    .accessibility_label(tr(l, "Run history", "运行记录"))
                    .tooltip(tr(l, "Run history", "运行记录"))
                    .on_click(move |_, _, cx| {
                        history.update(cx, |s, cx| {
                            s.store.open_schedule_history(Some(scope.clone()));
                            cx.notify();
                        })
                    }),
                )
            })
            .child(
                icon_button(
                    format!("sched-row-run-{id}"),
                    LucideIcon::Play,
                    ControlSize::Default,
                    p,
                )
                .accessibility_label(label)
                .tooltip(if busy {
                    tr(l, "Already running or queued", "已在运行或排队")
                } else {
                    label
                })
                .disabled(busy || self.mutating)
                .on_click(move |_, w, cx| {
                    actions::show_dialog(&run, &id, actions::Intent::Run, palette, w, cx)
                }),
            )
            .child(actions::menu(app, task, p, l, self.mutating))
            .into_any_element()
    }
}
