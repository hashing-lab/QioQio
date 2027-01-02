//! Row menus and focus-contained confirmations for the selected schedule.
use super::*;
use gpui_kit::component::{WindowExt as _, dialog::DialogEntrance};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Intent {
    Run,
    Delete,
    Error,
}

pub(crate) fn busy(task: &ScheduledTask) -> bool {
    task.active_run_id.is_some()
        || matches!(
            task.last_status,
            ScheduleRunStatus::Running | ScheduleRunStatus::Queued
        )
}

pub(super) fn menu(
    app: &Entity<AppState>,
    task: &ScheduledTask,
    p: &DesktopPalette,
    l: Locale,
    disabled: bool,
) -> AnyElement {
    let state = app.clone();
    let id = task.id.clone();
    let pal = *p;
    let label = tr(l, "More actions", "更多操作");
    icon_button(
        format!("sched-row-menu-{id}"),
        LucideIcon::Ellipsis,
        ControlSize::Default,
        p,
    )
    .disabled(disabled)
    .accessibility_label(label)
    .tooltip(label)
    .on_click(move |event, window, cx| {
        let store = &state.read(cx).store;
        let Some(task) = store.scheduled_tasks.iter().find(|t| t.id == id) else {
            return;
        };
        let enabled = task.enabled;
        let edit = state.clone();
        let edit_id = id.clone();
        let toggle = state.clone();
        let toggle_id = id.clone();
        let delete = state.clone();
        let delete_id = id.clone();
        let mut menu = ContextMenuBuilder::new(format!("schedule-actions-{id}")).item(
            "schedule-edit",
            tr(l, "Edit task…", "编辑任务…"),
            Some(LucideIcon::Pencil),
            move |_, cx| {
                edit.update(cx, |s, cx| {
                    if s.store.scheduled_tasks.iter().any(|t| t.id == edit_id) {
                        s.store.open_schedule_editor(Some(edit_id.clone()));
                        cx.notify();
                    }
                })
            },
        );
        if store.bound_thread_title_for_schedule(task).is_some()
            && let Some(tid) = task.thread_id.clone()
        {
            let chat = state.clone();
            menu = menu.item(
                "schedule-open-thread",
                tr(l, "Open chat", "打开对话"),
                Some(LucideIcon::MessageSquare),
                move |_, cx| {
                    chat.update(cx, |s, cx| {
                        s.store.open_schedule_thread(&tid);
                        cx.notify();
                    })
                },
            );
        }
        let menu = menu
            .item(
                "schedule-toggle",
                if enabled {
                    tr(l, "Pause schedule", "暂停任务")
                } else {
                    tr(l, "Resume schedule", "恢复任务")
                },
                Some(if enabled {
                    LucideIcon::Pause
                } else {
                    LucideIcon::Play
                }),
                move |_, cx| {
                    toggle.update(cx, |s, cx| {
                        if s.store
                            .scheduled_tasks
                            .iter()
                            .any(|t| t.id == toggle_id && t.enabled == enabled)
                        {
                            s.toggle_schedule_enabled_live(toggle_id.clone(), cx)
                        }
                    })
                },
            )
            .separator()
            .danger_item(
                "schedule-delete",
                tr(l, "Delete task…", "删除任务…"),
                Some(LucideIcon::Trash),
                move |window, cx| show_dialog(&delete, &delete_id, Intent::Delete, pal, window, cx),
            );
        open_context_menu(&state, event.position(), menu, window, cx);
    })
    .into_any_element()
}

fn can_confirm(current: Option<&ScheduledTask>, stamp: i64, intent: Intent) -> bool {
    current
        .is_some_and(|task| task.updated_at_ms == stamp && (intent != Intent::Run || !busy(task)))
}

pub(crate) fn show_dialog(
    app: &Entity<AppState>,
    id: &str,
    intent: Intent,
    p: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let Some(task) = store.scheduled_tasks.iter().find(|t| t.id == id) else {
        return;
    };
    let task = task.clone();
    let state = app.clone();
    let title = match intent {
        Intent::Run => tr(l, "Run this task now?", "立即运行任务？"),
        Intent::Delete => tr(l, "Delete this task?", "删除定时任务？"),
        Intent::Error => tr(l, "Error details", "错误详情"),
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let store = &state.read(cx).store;
        let current = store.scheduled_tasks.iter().find(|t| t.id == task.id);
        let allow = intent == Intent::Error || can_confirm(current, task.updated_at_ms, intent);
        let description = match intent {
            _ if !allow => tr(
                l,
                "This task changed. Close this dialog and check the list.",
                "任务状态已变化，请关闭弹窗后重新查看。",
            ),
            Intent::Run => tr(
                l,
                "Start one run using the saved instructions and permissions.",
                "将按任务中保存的指令和权限执行一次。",
            ),
            Intent::Delete => tr(
                l,
                "This stops future runs. Deleting the schedule cannot be undone.",
                "删除后将不再按计划执行，此操作无法撤销。",
            ),
            Intent::Error => task.last_error.as_deref().unwrap_or_default(),
        };
        // The native dialog already scrolls its body and keeps the footer pinned.
        let mut body = v_flex()
            .id("sched-action-dialog")
            .flex_shrink_0()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_size(p.fonts.body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .id("sched-dialog-title")
                    .flex_shrink_0()
                    .min_h(p.controls.default_h)
                    .test_support()
                    .child(task.title.clone()),
            )
            .child(
                div()
                    .id("sched-dialog-description")
                    .test_support()
                    .flex_shrink_0()
                    .text_size(p.fonts.sm)
                    .text_color(p.text_secondary)
                    .when(intent == Intent::Error, |d| {
                        d.bg(p.bg_sidebar)
                            .rounded_md()
                            .p_3()
                            .font_family(p.mono_font_family)
                    })
                    .child(description.to_owned()),
            );
        if intent == Intent::Run && allow {
            let mode = crate::domain::schedule_to_work_mode(task.work_mode);
            let target = store
                .bound_thread_title_for_schedule(&task)
                .unwrap_or_else(|| match task.effective_session_mode() {
                    ScheduleSessionMode::NewThreadEachRun => tr(l, "New chat", "新建对话").into(),
                    ScheduleSessionMode::ReuseThread => {
                        tr(l, "No linked chat", "未绑定对话").into()
                    }
                });
            body = body.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::MessageSquare)
                            .size(p.controls.icon_sm)
                            .text_color(p.text_muted),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(p.fonts.xs)
                            .text_color(p.text_secondary)
                            .child(target),
                    )
                    .child(
                        div()
                            .text_size(p.fonts.xs)
                            .text_color(if mode == WorkMode::FullAccess {
                                p.warning
                            } else {
                                p.text_primary
                            })
                            .child(work_mode_label(mode, l)),
                    ),
            );
        }
        let mut footer = h_flex().w_full().items_center().justify_end().gap_2();
        if intent == Intent::Error {
            footer = footer.child(crate::ui::controls::QuietCopyButton::new(
                "sched-error-copy",
                tr(l, "Copy error", "复制错误"),
                task.last_error.clone().unwrap_or_default(),
                ControlTone::Secondary,
                ControlSize::Default,
                &p,
            ));
        }
        let cancel = match intent {
            Intent::Delete => "sched-delete-cancel",
            Intent::Run => "sched-run-cancel",
            Intent::Error => "sched-error-close",
        };
        footer = footer.child(
            action_button(
                cancel,
                if intent == Intent::Error {
                    tr(l, "Close", "关闭")
                } else {
                    tr(l, "Cancel", "取消")
                },
                ControlTone::Ghost,
                ControlSize::Default,
                &p,
            )
            .on_click(|_, window, cx| window.close_dialog(cx)),
        );
        if intent != Intent::Error {
            let (button, label, tone) = if intent == Intent::Run {
                (
                    "sched-run-confirm",
                    tr(l, "Run now", "立即运行"),
                    ControlTone::Primary,
                )
            } else {
                (
                    "sched-delete-confirm",
                    tr(l, "Delete task", "删除任务"),
                    ControlTone::Danger,
                )
            };
            let app = state.clone();
            let id = task.id.clone();
            let stamp = task.updated_at_ms;
            footer = footer.child(
                action_button(button, label, tone, ControlSize::Default, &p)
                    .disabled(!allow)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        app.update(cx, |s, cx| {
                            let current = s.store.scheduled_tasks.iter().find(|t| t.id == id);
                            if !can_confirm(current, stamp, intent) {
                                return;
                            }
                            if intent == Intent::Run {
                                s.run_schedule_now_live(id.clone(), cx)
                            } else {
                                s.delete_schedule_live(id.clone(), cx)
                            }
                        })
                    }),
            );
        }
        dialog
            .title(title)
            .width(px(if intent == Intent::Error { 560. } else { 440. }))
            .centered()
            .entrance(DialogEntrance::None)
            .child(body.test_support())
            .footer(footer)
    });
}
