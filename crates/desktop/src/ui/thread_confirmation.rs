use std::rc::Rc;

use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, ParentElement as _, Styled as _, Window, div,
    px,
};

use crate::domain::Thread;
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadAction {
    Archive,
    Delete,
}

impl ThreadAction {
    fn accepts(self, thread: &Thread) -> bool {
        match self {
            Self::Archive => !thread.archived,
            Self::Delete => !thread.status.is_active_work(),
        }
    }

    pub(crate) fn label(self, locale: Locale, count: usize) -> String {
        match (self, locale, count) {
            (Self::Archive, _, 1) => tr(locale, "Archive thread", "归档对话").into(),
            (Self::Delete, _, 1) => tr(locale, "Delete thread", "删除对话").into(),
            (Self::Archive, Locale::ZhCn, n) => format!("归档 {n} 条对话"),
            (Self::Delete, Locale::ZhCn, n) => format!("删除 {n} 条对话"),
            (Self::Archive, Locale::EnUs, n) => format!("Archive {n} threads"),
            (Self::Delete, Locale::EnUs, n) => format!("Delete {n} threads"),
        }
    }
}

pub(crate) fn request_thread_action(
    app_state: &Entity<AppState>,
    id: &str,
    action: ThreadAction,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    confirm_thread_action(app_state, vec![id.to_owned()], action, palette, window, cx);
}

pub(crate) fn confirm_thread_action(
    app_state: &Entity<AppState>,
    ids: Vec<String>,
    action: ThreadAction,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    if ids.is_empty() || window.has_active_dialog(cx) {
        return;
    }
    let initial_store = &app_state.read(cx).store;
    let targets: Vec<_> = ids
        .iter()
        .filter_map(|id| initial_store.threads.iter().find(|thread| thread.id == *id))
        .map(|thread| (thread.id.clone(), thread.archived))
        .collect();
    if targets.len() != ids.len() {
        return;
    }
    let targets = Rc::new(targets);
    let app_state = app_state.clone();
    window.open_alert_dialog(cx, move |dialog, window, cx| {
        let store = &app_state.read(cx).store;
        let locale = store.active_locale();
        let count = targets.len();
        let label = action.label(locale, count);
        let threads: Vec<_> = targets
            .iter()
            .filter_map(|(id, archived)| {
                store
                    .threads
                    .iter()
                    .find(|thread| thread.id == *id && thread.archived == *archived)
            })
            .collect();
        let single_name = (count == 1)
            .then(|| threads.first().map(|t| t.display_title(locale).to_owned()))
            .flatten();
        let title = if count == 1 {
            match (action, single_name.as_deref()) {
                (ThreadAction::Archive, Some(name)) => match locale {
                    Locale::EnUs => format!("Archive \"{name}\"?"),
                    Locale::ZhCn => format!("归档「{name}」？"),
                },
                (ThreadAction::Archive, None) => {
                    tr(locale, "Archive thread?", "归档这条对话？").into()
                }
                (ThreadAction::Delete, Some(name)) => match locale {
                    Locale::EnUs => format!("Delete \"{name}\"?"),
                    Locale::ZhCn => format!("删除「{name}」？"),
                },
                (ThreadAction::Delete, None) => {
                    tr(locale, "Delete thread?", "删除这条对话？").into()
                }
            }
        } else if locale == Locale::ZhCn {
            format!("{label}？")
        } else {
            format!("{label}?")
        };
        let changed = threads.len() != count;
        let working = threads.iter().any(|thread| thread.status.is_active_work());
        let can_submit = !changed && threads.iter().all(|thread| action.accepts(thread));
        let detail = if changed {
            tr(
                locale,
                "The selection changed. Cancel and select it again.",
                "所选对话已变化，请取消后重新选择。",
            )
        } else {
            match (action, working) {
                (ThreadAction::Archive, false) => tr(
                    locale,
                    "You can restore archived threads later.",
                    "之后可以从「已归档」恢复。",
                ),
                (ThreadAction::Archive, true) => tr(
                    locale,
                    "Active work will stop. You can restore archived threads later.",
                    "正在运行的对话会先停止。之后可以从「已归档」恢复。",
                ),
                (ThreadAction::Delete, false) => tr(
                    locale,
                    "Deleted conversation history cannot be recovered here.",
                    "删除后的对话记录无法在这里恢复。",
                ),
                (ThreadAction::Delete, true) => tr(
                    locale,
                    "Stop active work in the selected threads before deleting them.",
                    "请先停止所选对话中正在运行的任务，再删除。",
                ),
            }
        };
        let selection_limit =
            px(230.0).min((window.viewport_size().height - px(265.0)).max(px(64.0)));
        let rows = threads.into_iter().map(|thread| {
            let name = thread.display_title(locale);
            let label = if count > 1 {
                store
                    .projects
                    .iter()
                    .find(|project| project.id == thread.project_id)
                    .map_or_else(
                        || name.to_owned(),
                        |project| format!("{name} · {}", project.name),
                    )
            } else {
                name.to_owned()
            };
            div()
                .id(ElementId::Name(
                    format!("thread-action-target-{}", thread.id).into(),
                ))
                .min_w_0()
                .text_color(palette.text_primary)
                .child(label)
                .test_support()
        });
        let bound_enabled_count: usize = targets
            .iter()
            .map(|(id, _)| store.enabled_schedules_bound_to_thread(id).len())
            .sum();
        let bound_total_count: usize = targets
            .iter()
            .map(|(id, _)| store.schedules_bound_to_thread(id).len())
            .sum();
        let schedule_warning = match action {
            ThreadAction::Archive if bound_enabled_count > 0 => Some(match locale {
                Locale::ZhCn => format!(
                    "关联的 {bound_enabled_count} 条启用中定时任务将自动暂停（恢复归档后可手动重启）。"
                ),
                Locale::EnUs => format!(
                    "{bound_enabled_count} enabled schedule(s) bound to this thread will be paused automatically."
                ),
            }),
            ThreadAction::Delete if bound_total_count > 0 => Some(match locale {
                Locale::ZhCn => format!(
                    "关联的 {bound_total_count} 条定时任务将自动暂停并解除对话绑定。"
                ),
                Locale::EnUs => format!(
                    "{bound_total_count} schedule(s) bound to this thread will be paused and unbound."
                ),
            }),
            _ => None,
        };
        let body = v_flex()
            .id("thread-action-dialog")
            .min_w_0()
            .gap_3()
            .child(
                v_flex()
                    .id("thread-action-targets")
                    .max_h(selection_limit)
                    .overflow_y_scrollbar()
                    .gap_2()
                    .pr_2()
                    .children(rows),
            )
            .child(
                div()
                    .text_color(if can_submit {
                        palette.text_secondary
                    } else {
                        palette.danger
                    })
                    .child(detail),
            )
            .when_some(schedule_warning, |col, warning| {
                col.child(
                    div()
                        .id("thread-action-schedule-warning")
                        .text_size(palette.fonts.xs)
                        .text_color(palette.warning)
                        .child(warning)
                        .test_support(),
                )
            })
            .test_support();

        let targets_on_confirm = Rc::clone(&targets);
        let state_on_confirm = app_state.clone();
        dialog
            .title(title)
            .entrance(DialogEntrance::None)
            .centered()
            // Enter on the dialog itself is never approval; the action button must be activated.
            .on_ok(|_, _, _| false)
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        action_button(
                            "thread-action-cancel",
                            tr(locale, "Cancel", "取消"),
                            ControlTone::Ghost,
                            ControlSize::Default,
                            &palette,
                        )
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        action_button(
                            "thread-action-confirm",
                            label,
                            if action == ThreadAction::Delete {
                                ControlTone::Danger
                            } else {
                                ControlTone::Primary
                            },
                            ControlSize::Default,
                            &palette,
                        )
                        .disabled(!can_submit)
                        .on_click(move |_, window, cx| {
                            let applied = state_on_confirm.update(cx, |state, cx| {
                                let complete = targets_on_confirm.iter().all(|(id, archived)| {
                                    state.store.threads.iter().any(|thread| {
                                        thread.id == *id
                                            && thread.archived == *archived
                                            && action.accepts(thread)
                                    })
                                });
                                if !complete {
                                    cx.notify();
                                    return false;
                                }
                                let ids: Vec<_> = targets_on_confirm
                                    .iter()
                                    .map(|(id, _)| id.clone())
                                    .collect();
                                match action {
                                    ThreadAction::Archive => {
                                        state.pause_schedules_for_archived_threads(&ids, cx);
                                        state.store.archive_threads(&ids);
                                    }
                                    ThreadAction::Delete => {
                                        state.pause_and_unbind_schedules_for_deleted_threads(&ids, cx);
                                        for id in ids {
                                            state.store.delete_thread(&id);
                                        }
                                    }
                                }
                                state.store.sidebar_selection.clear_range();
                                cx.notify();
                                true
                            });
                            if applied {
                                window.close_dialog(cx);
                            } else {
                                window.refresh();
                            }
                        }),
                    ),
            )
    });
}
