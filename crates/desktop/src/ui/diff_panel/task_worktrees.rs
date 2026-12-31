//! Compact task-scoped Git worktree selector and Merge/Discard controls rendered inside
//! `DiffPanel` ONLY when the active Room thread has non-empty `room_config.task_worktrees`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use crate::domain::{DiffScope, RoomTaskWorktree};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_task_worktrees_bar(
    app_state: &Entity<AppState>,
    thread_id: String,
    worktrees: Vec<RoomTaskWorktree>,
    scope: &DiffScope,
    op_in_flight: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let active_task_id = match scope {
        DiffScope::TaskWorktree { task_id, .. } => Some(task_id.as_str()),
        _ => None,
    };
    let count = worktrees.len();
    let header_title = match locale {
        Locale::EnUs => format!("Task worktrees ({count})"),
        Locale::ZhCn => format!("任务 Worktree ({count})"),
    };
    let st_base = app_state.clone();
    let pal = *palette;

    v_flex()
        .id("diff-task-worktrees-bar")
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .gap_1p5()
        .bg(palette.bg_sidebar)
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::GitBranch)
                                .size(palette.icon(12.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(header_title),
                        ),
                )
                .when(active_task_id.is_some(), |hdr| {
                    hdr.child(
                        action_button(
                            "diff-wt-base-pill",
                            tr(locale, "Base workspace", "主工作区"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_base.update(cx, |s, cx| {
                                s.store.diff_scope = DiffScope::Uncommitted;
                                s.refresh_live_git_diff(cx);
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
        .child(v_flex().w_full().gap_1().children(worktrees.into_iter().map(
            |wt| {
                let is_active = active_task_id == Some(wt.task_id.as_str());
                let branch_label = if wt.branch.trim().is_empty() {
                    wt.task_id.clone()
                } else {
                    wt.branch.clone()
                };
                let handle_tag = wt
                    .member_handle
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|h| format!("@{h}"));
                let tip = if wt.summary.trim().is_empty() {
                    format!("{branch_label}\n{}", wt.path)
                } else {
                    format!("{branch_label}\n{}\n{}", wt.summary, wt.path)
                };

                let st_sel = app_state.clone();
                let tid_sel = thread_id.clone();
                let task_sel = wt.task_id.clone();

                let st_merge = app_state.clone();
                let tid_merge = thread_id.clone();
                let task_merge = wt.task_id.clone();

                let st_discard = app_state.clone();
                let tid_discard = thread_id.clone();
                let task_discard = wt.task_id.clone();
                let branch_confirm = branch_label.clone();
                let path_confirm = wt.path.clone();

                let discard_tip = tr(locale, "Discard worktree", "删除 Worktree");

                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("diff-wt-pill-{}", wt.task_id).into()))
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .h(palette.controls.compact_h)
                            .px_2()
                            .gap_1p5()
                            .items_center()
                            .rounded(palette.controls.radius_sm)
                            .bg(if is_active {
                                palette.accent_soft
                            } else {
                                palette.bg_surface
                            })
                            .border_1()
                            .border_color(if is_active {
                                palette.accent
                            } else {
                                palette.border_subtle
                            })
                            .hover(|s| s.border_color(palette.accent))
                            .tooltip(move |window, cx| {
                                Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .on_click(move |_, _, cx| {
                                let tid = tid_sel.clone();
                                let task_id = task_sel.clone();
                                st_sel.update(cx, |s, cx| {
                                    s.select_task_worktree_diff(tid, task_id, cx);
                                });
                            })
                            .when_some(handle_tag, |pill, tag| {
                                pill.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.accent)
                                        .child(tag),
                                )
                            })
                            .child(
                                inline_label(branch_label, palette.fonts.xs, palette)
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_active {
                                        palette.accent
                                    } else {
                                        palette.text_primary
                                    }),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                action_button(
                                    ElementId::Name(
                                        format!("diff-wt-merge-{}", wt.task_id).into(),
                                    ),
                                    tr(locale, "Merge", "合并"),
                                    if is_active {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Secondary
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::GitMerge))
                                .disabled(op_in_flight)
                                .on_click(move |_, _, cx| {
                                    let tid = tid_merge.clone();
                                    let task_id = task_merge.clone();
                                    st_merge.update(cx, |s, cx| {
                                        s.merge_task_worktree(tid, task_id, cx);
                                    });
                                }),
                            )
                            .child(
                                icon_button(
                                    ElementId::Name(
                                        format!("diff-wt-discard-{}", wt.task_id).into(),
                                    ),
                                    LucideIcon::Trash,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .accessibility_label(discard_tip)
                                .tooltip(discard_tip)
                                .disabled(op_in_flight)
                                .on_click(move |_, window, cx| {
                                    let st_confirm = st_discard.clone();
                                    let tid = tid_discard.clone();
                                    let task_id = task_discard.clone();
                                    let branch_lbl = branch_confirm.clone();
                                    let path_lbl = path_confirm.clone();
                                    window.open_alert_dialog(cx, move |dialog, _, cx| {
                                        let loc = st_confirm.read(cx).store.active_locale();
                                        let st_do = st_confirm.clone();
                                        let tid_do = tid.clone();
                                        let task_do = task_id.clone();
                                        let title = match loc {
                                            Locale::EnUs => {
                                                format!("Discard worktree \"{branch_lbl}\"?")
                                            }
                                            Locale::ZhCn => {
                                                format!("删除 Worktree「{branch_lbl}」？")
                                            }
                                        };
                                        let detail = match loc {
                                            Locale::EnUs => format!(
                                                "This deletes the isolated worktree at {path_lbl}. Uncommitted changes inside it will be lost."
                                            ),
                                            Locale::ZhCn => format!(
                                                "将删除位于 {path_lbl} 的隔离 Worktree，其中未提交的更改将会丢失。"
                                            ),
                                        };
                                        dialog
                                            .title(title)
                                            .entrance(DialogEntrance::None)
                                            .centered()
                                            .on_ok(|_, _, _| false)
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.sm)
                                                    .text_color(pal.text_secondary)
                                                    .child(detail),
                                            )
                                            .footer(
                                                h_flex()
                                                    .w_full()
                                                    .justify_end()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "diff-wt-discard-cancel",
                                                            tr(loc, "Cancel", "取消"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Default,
                                                            &pal,
                                                        )
                                                        .on_click(|_, window, cx| {
                                                            window.close_dialog(cx);
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "diff-wt-discard-confirm",
                                                            tr(
                                                                loc,
                                                                "Delete worktree",
                                                                "删除 Worktree",
                                                            ),
                                                            ControlTone::Danger,
                                                            ControlSize::Default,
                                                            &pal,
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            let tid = tid_do.clone();
                                                            let task_id = task_do.clone();
                                                            st_do.update(cx, |s, cx| {
                                                                s.discard_task_worktree(
                                                                    tid, task_id, cx,
                                                                );
                                                            });
                                                            window.close_dialog(cx);
                                                        }),
                                                    ),
                                            )
                                    });
                                }),
                            ),
                    )
            },
        )))
        .test_support()
}
