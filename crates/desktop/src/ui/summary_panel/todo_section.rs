//! 摘要面板「待办清单（Todos）」分区：展示待办、进行中回退、已完成折叠与新增。
//!
//! 待办状态（Pending / InProgress / Completed）与生命周期由 Agent 统一管理，
//! Desktop 端不提供人工改状态或删除/清理入口；保留新增与展开折叠交互。
//! 保持无内部滚动条设计：超出视口预算的条目通过手风琴折叠/展开控制高度；
//! 保留既有元素 ID（`summary-sec-next`、`sum-next-*`、`summary-task-add` 等）兼容自动化 UI 回归。

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{SummaryCompletedTodo, ThreadSummarySnapshot};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, SummaryQuickAddTarget, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::controls::inline_label;
use crate::ui::motion;

use super::SummaryRowBudget;
use super::sections::{collapsible_section_header_row, render_inline_quick_add};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_todos_section(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    snap: &ThreadSummarySnapshot,
    budget: SummaryRowBudget,
    show_active_inline: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let collapsed = store.summary_expand.next_steps_collapsed;
    let expanded = store.summary_expand.next_steps_expanded;
    let completed_expanded = store.summary_expand.completed_todos_expanded;
    let adding_task = store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Task);
    let st_add = app_state.clone();
    let add_tip = tr(locale, "Add todo", "新增待办");
    let count_badge = if snap.tasks_total > 0 {
        Some(format!("{}/{}", snap.tasks_done, snap.tasks_total))
    } else if !snap.next_steps.is_empty() {
        Some(snap.next_steps.len().to_string())
    } else {
        None
    };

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
            tr(locale, "Todos", "待办"),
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

        if snap.tasks_total > 0 {
            let ratio = (snap.tasks_done as f32 / snap.tasks_total as f32).clamp(0.0, 1.0);
            let fill_w = if snap.tasks_done == 0 {
                0.0
            } else {
                ratio.max(0.05)
            };
            body = body.child(
                div().w_full().px_2().pb_0p5().child(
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
                                .bg(if snap.tasks_done == snap.tasks_total {
                                    palette.success
                                } else {
                                    palette.accent
                                })
                                .w(gpui_kit::relative(fill_w)),
                        ),
                ),
            );
        }

        if show_active_inline
            && let Some(ref cur) = snap.current_task
            && let Some(ref tid) = cur.editable_task_id
        {
            let row_tip = match locale {
                Locale::EnUs => format!("{} · In Progress (managed by Agent)", cur.title),
                Locale::ZhCn => format!("{} · 进行中（由 Agent 管理）", cur.title),
            };
            body = body.child(
                h_flex()
                    .id(ElementId::Name(format!("sum-todo-active-{tid}").into()))
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .bg(palette.accent_soft.opacity(0.55))
                    .tooltip(move |window, cx| Tooltip::new(row_tip.clone()).build(window, cx))
                    .child(
                        div()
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
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(cur.title.clone()),
                    )
                    .test_support(),
            );
        }

        let pending_total = snap.next_steps.len();
        let pending_limit = if expanded {
            budget.expanded_limit.min(pending_total)
        } else {
            budget.preview_limit.min(pending_total)
        };

        for step in snap.next_steps.iter().take(pending_limit) {
            let row_tip = match locale {
                Locale::EnUs => format!("{} · Pending (managed by Agent)", step.title),
                Locale::ZhCn => format!("{} · 待办（由 Agent 管理）", step.title),
            };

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
                    .tooltip(move |window, cx| Tooltip::new(row_tip.clone()).build(window, cx))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(11.0))
                            .rounded_full()
                            .border_1()
                            .border_color(palette.border),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_primary)
                            .child(step.title.clone()),
                    )
                    .test_support(),
            );
        }

        if pending_total > budget.preview_limit {
            let st_more = app_state.clone();
            let hidden_count = pending_total.saturating_sub(budget.preview_limit);
            let extra_capped = expanded
                .then(|| pending_total.saturating_sub(pending_limit))
                .filter(|&n| n > 0);
            body = body.child(render_expand_toggle_row(
                st_more,
                expanded,
                hidden_count,
                extra_capped,
                locale,
                palette,
            ));
        }

        let completed_total = snap.completed_todos.len();
        if completed_total > 0 {
            if pending_total == 0 {
                let st_toggle_done = app_state.clone();
                body = body.child(render_all_done_summary_row(
                    st_toggle_done,
                    completed_total,
                    expanded,
                    locale,
                    palette,
                ));
                if expanded {
                    let done_limit = budget.expanded_limit.min(completed_total);
                    for item in snap.completed_todos.iter().take(done_limit) {
                        body = body.child(render_completed_todo_row(item, locale, palette));
                    }
                    if completed_total > done_limit {
                        let rem = completed_total - done_limit;
                        body = body.child(
                            div()
                                .w_full()
                                .pl(px(26.0))
                                .pr_2()
                                .py_0p5()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => format!("+{rem} more"),
                                    Locale::ZhCn => format!("还有 {rem} 项"),
                                }),
                        );
                    }
                }
            } else {
                let st_done_toggle = app_state.clone();
                let completed_label = match locale {
                    Locale::EnUs => format!("Completed ({completed_total})"),
                    Locale::ZhCn => format!("已完成 ({completed_total})"),
                };
                body = body.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px_1p5()
                        .pt_0p5()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            h_flex()
                                .id("sum-todo-completed-toggle")
                                .cursor_pointer()
                                .px_1()
                                .py_0p5()
                                .rounded_sm()
                                .items_center()
                                .gap_1()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_done_toggle.update(cx, |s, cx| {
                                        s.store.summary_expand.completed_todos_expanded =
                                            !s.store.summary_expand.completed_todos_expanded;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(if completed_expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(palette.icon(10.5))
                                    .text_color(palette.text_muted),
                                )
                                .child(
                                    Icon::new(LucideIcon::CircleCheck)
                                        .size(palette.icon(11.5))
                                        .text_color(palette.success),
                                )
                                .child(
                                    inline_label(completed_label, palette.fonts.micro, palette)
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        ),
                );

                if completed_expanded {
                    let cap = budget.expanded_limit.min(6).min(completed_total);
                    for item in snap.completed_todos.iter().take(cap) {
                        body = body.child(render_completed_todo_row(item, locale, palette));
                    }
                }
            }
        }

        sec = sec.child(motion::animate_expand_reveal(
            body,
            ElementId::Name(
                format!("anim-sum-next-body-{expanded}-{completed_expanded}").into(),
            ),
        ));
    }

    sec.test_support().into_any_element()
}

fn render_expand_toggle_row(
    app_state: Entity<AppState>,
    expanded: bool,
    hidden_count: usize,
    extra_capped: Option<usize>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .pl(px(26.0))
        .pr_2()
        .py_0p5()
        .child(
            div()
                .id("sum-next-expand-toggle")
                .cursor_pointer()
                .rounded_sm()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .hover(|s| s.text_color(palette.text_primary))
                .on_click(move |_, _, cx| {
                    app_state.update(cx, |s, cx| {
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
        })
        .into_any_element()
}

fn render_all_done_summary_row(
    app_state: Entity<AppState>,
    completed_total: usize,
    expanded: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let summary_text = match locale {
        Locale::EnUs => format!("All {completed_total} done"),
        Locale::ZhCn => format!("全部 {completed_total} 项已完成"),
    };
    let toggle_text = if expanded {
        tr(locale, "Hide", "收起")
    } else {
        tr(locale, "View", "查看")
    };

    h_flex()
        .id("sum-todo-all-done")
        .w_full()
        .px_2()
        .py_0p5()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(LucideIcon::CircleCheck)
                        .size(palette.icon(12.0))
                        .text_color(palette.success),
                )
                .child(
                    inline_label(summary_text, palette.fonts.xs, palette)
                        .text_color(palette.text_secondary),
                ),
        )
        .child(
            div()
                .id("sum-next-expand-toggle")
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_sm()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .hover(|s| s.text_color(palette.text_primary))
                .on_click(move |_, _, cx| {
                    app_state.update(cx, |s, cx| {
                        s.store
                            .summary_expand
                            .toggle_section_expanded(SummarySectionKind::NextSteps);
                        cx.notify();
                    });
                })
                .child(toggle_text)
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

fn render_completed_todo_row(
    item: &SummaryCompletedTodo,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let row_tip = match locale {
        Locale::EnUs => format!("{} · Completed (managed by Agent)", item.title),
        Locale::ZhCn => format!("{} · 已完成（由 Agent 管理）", item.title),
    };

    h_flex()
        .id(ElementId::Name(format!("sum-done-{}", item.id).into()))
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .gap_1p5()
        .items_center()
        .rounded_md()
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(row_tip.clone()).build(window, cx))
        .child(
            Icon::new(LucideIcon::CircleCheck)
                .size(palette.icon(12.5))
                .text_color(palette.success),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .line_through()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_muted)
                .child(item.title.clone()),
        )
        .test_support()
        .into_any_element()
}
