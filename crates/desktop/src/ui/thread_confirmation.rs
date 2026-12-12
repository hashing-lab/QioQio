use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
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
    fn accepts(self, thread: &Thread, archived: bool) -> bool {
        thread.archived == archived
            && match self {
                Self::Archive => !archived,
                Self::Delete => !thread.status.is_active_work(),
            }
    }

    fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Archive => tr(locale, "Archive", "归档"),
            Self::Delete => tr(locale, "Delete", "删除"),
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
    if window.has_active_dialog(cx) {
        return;
    }
    let Some(archived) = app_state
        .read(cx)
        .store
        .threads
        .iter()
        .find(|thread| thread.id == id)
        .map(|thread| thread.archived)
    else {
        return;
    };
    let app_state = app_state.clone();
    let initial_id = id.to_owned();
    let batch = Rc::new(Cell::new(false));
    let selected = Rc::new(RefCell::new(HashSet::from([id.to_owned()])));

    window.open_alert_dialog(cx, move |dialog, window, cx| {
        let store = &app_state.read(cx).store;
        let locale = store.active_locale();
        let destructive = action == ThreadAction::Delete;
        let initial = store.threads.iter().find(|thread| thread.id == initial_id);
        let title = match (action, batch.get()) {
            (ThreadAction::Archive, false) => tr(locale, "Archive conversation?", "归档这条会话？"),
            (ThreadAction::Archive, true) => tr(locale, "Archive conversations?", "批量归档会话？"),
            (ThreadAction::Delete, false) => tr(locale, "Delete conversation?", "删除这条会话？"),
            (ThreadAction::Delete, true) => tr(locale, "Delete conversations?", "批量删除会话？"),
        };
        let selection = selected.borrow();
        let valid_count = store
            .threads
            .iter()
            .filter(|thread| selection.contains(&thread.id) && action.accepts(thread, archived))
            .count();
        let can_submit = valid_count > 0 && valid_count == selection.len();
        let working_selected = store
            .threads
            .iter()
            .any(|thread| selection.contains(&thread.id) && thread.status.is_active_work());
        let detail = match (action, working_selected) {
            (ThreadAction::Archive, false) => tr(
                locale,
                "You can restore archived conversations later.",
                "之后可以从「已归档」恢复。",
            ),
            (ThreadAction::Archive, true) => tr(
                locale,
                "Active work will stop. You can restore archived conversations later.",
                "正在运行的会话会先停止。之后可以从「已归档」恢复。",
            ),
            (ThreadAction::Delete, false) => tr(
                locale,
                "Deleted conversation history cannot be recovered here.",
                "删除后的会话记录无法在这里恢复。",
            ),
            (ThreadAction::Delete, true) => tr(
                locale,
                "Stop active work before deleting this conversation.",
                "请先停止会话中正在运行的任务，再删除。",
            ),
        };

        let mut body = v_flex()
            .id("thread-action-dialog")
            .min_w_0()
            .gap_3()
            .test_support();
        if batch.get() {
            let scroll_height =
                px(230.0).min((window.viewport_size().height - px(265.0)).max(px(64.0)));
            let mut candidates: Vec<_> = store
                .threads
                .iter()
                .filter(|thread| {
                    thread.archived == archived
                        && (thread.id == initial_id || action.accepts(thread, archived))
                })
                .collect();
            candidates.sort_by_key(|thread| {
                (
                    thread.id != initial_id,
                    std::cmp::Reverse(thread.last_activity_ms),
                )
            });
            body = body.child(
                v_flex()
                    .id("thread-action-batch-list")
                    .max_h(scroll_height)
                    .test_support()
                    .overflow_y_scrollbar()
                    .gap_2()
                    .pr_2()
                    .children(candidates.into_iter().map(|thread| {
                        let id = thread.id.clone();
                        let is_checked = selection.contains(&id);
                        let name = thread.display_title(locale);
                        let label = store
                            .projects
                            .iter()
                            .find(|project| project.id == thread.project_id)
                            .map_or_else(
                                || name.to_owned(),
                                |project| format!("{name} · {}", project.name),
                            );
                        let selected = Rc::clone(&selected);
                        Checkbox::new(ElementId::Name(format!("thread-action-select-{id}").into()))
                            .checked(is_checked)
                            .label(label)
                            .on_click(move |checked, window, _| {
                                if *checked {
                                    selected.borrow_mut().insert(id.clone());
                                } else {
                                    selected.borrow_mut().remove(&id);
                                }
                                window.refresh();
                            })
                    })),
            );
        } else if let Some(thread) = initial {
            body = body.child(
                div()
                    .text_color(palette.text_primary)
                    .child(thread.display_title(locale).to_owned()),
            );
        }
        if !can_submit && valid_count != selection.len() && !working_selected {
            body = body.child(div().text_color(palette.danger).child(tr(
                locale,
                "The selection changed. Cancel and try again.",
                "所选会话的状态已变化，请取消后重试。",
            )));
        }
        body = body.child(div().text_color(palette.text_secondary).child(detail));

        let mut footer = h_flex().w_full().items_center().justify_between().gap_2();
        if !batch.get()
            && store
                .threads
                .iter()
                .any(|thread| thread.id != initial_id && action.accepts(thread, archived))
        {
            let batch = Rc::clone(&batch);
            footer = footer.child(
                action_button(
                    "thread-action-batch",
                    tr(locale, "Select more", "再选几条"),
                    ControlTone::Ghost,
                    ControlSize::Default,
                    &palette,
                )
                .on_click(move |_, window, _| {
                    batch.set(true);
                    window.refresh();
                }),
            );
        }
        let label = if batch.get() {
            match (action, locale, valid_count) {
                (ThreadAction::Archive, Locale::ZhCn, n) => format!("归档 {n} 条"),
                (ThreadAction::Delete, Locale::ZhCn, n) => format!("删除 {n} 条"),
                (ThreadAction::Archive, Locale::EnUs, n) => format!("Archive {n}"),
                (ThreadAction::Delete, Locale::EnUs, n) => format!("Delete {n}"),
            }
        } else {
            action.label(locale).to_owned()
        };
        drop(selection);
        let selection_on_confirm = Rc::clone(&selected);
        let state_on_confirm = app_state.clone();
        dialog
            .title(title)
            .entrance(DialogEntrance::None)
            .centered()
            // A bare Enter on the dialog must never confirm a destructive action.
            .on_ok(|_, _, _| false)
            .child(body)
            .footer(
                footer.child(
                    h_flex()
                        .ml_auto()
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
                                if destructive {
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
                                    let selected = selection_on_confirm.borrow();
                                    let ids: Vec<_> = state
                                        .store
                                        .threads
                                        .iter()
                                        .filter(|thread| {
                                            selected.contains(&thread.id)
                                                && action.accepts(thread, archived)
                                        })
                                        .map(|thread| thread.id.clone())
                                        .collect();
                                    if ids.is_empty() || ids.len() != selected.len() {
                                        cx.notify();
                                        return false;
                                    }
                                    match action {
                                        ThreadAction::Archive => state.store.archive_threads(&ids),
                                        ThreadAction::Delete => {
                                            for id in ids {
                                                state.store.delete_thread(&id);
                                            }
                                        }
                                    }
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
                ),
            )
    });
}
