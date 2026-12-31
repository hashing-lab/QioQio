//! 摘要面板「实时视图」(`Live Views`) 分区：与右侧浏览器标签生命周期解耦，支持单会话多个观测地址、
//! 在线状态指示、快速打开/收起、内联快捷添加与移除。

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

use crate::domain::LiveViewHealth;
use crate::i18n::{Locale, tr};
use crate::state::{AppState, SummaryQuickAddTarget, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::motion;

use super::SummaryRowBudget;
use super::sections::{collapsible_section_header_row, render_inline_quick_add};

struct LiveViewRowModel {
    id: String,
    title: String,
    subtitle: String,
    url: String,
    health: LiveViewHealth,
    is_viewing: bool,
}

pub(super) fn render_live_views_section(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    budget: SummaryRowBudget,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    let adding = store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::LiveView);
    let rows: Vec<LiveViewRowModel> = store
        .active_thread_live_views()
        .into_iter()
        .filter(|v| !v.url.trim().is_empty())
        .map(|v| LiveViewRowModel {
            id: v.id.clone(),
            title: v.display_title().to_owned(),
            subtitle: v.subtitle.clone(),
            url: v.url.clone(),
            health: v.health,
            is_viewing: store.is_live_view_currently_viewing(v),
        })
        .collect();
    if rows.is_empty() && !adding {
        return None;
    }

    let collapsed = store.summary_expand.live_views_collapsed;
    let expanded = store.summary_expand.live_views_expanded;
    let total = rows.len();
    let online_count = rows
        .iter()
        .filter(|r| r.health == LiveViewHealth::Online)
        .count();
    let count_badge = if total == 0 {
        None
    } else if online_count > 0 && online_count < total {
        Some(format!("{online_count}/{total}"))
    } else {
        Some(total.to_string())
    };

    let st_add = app_state.clone();
    let add_tip = tr(locale, "Add live view URL", "添加实时视图地址");
    let add_btn = h_flex()
        .id("summary-live-view-add")
        .cursor_pointer()
        .size(palette.controls.compact_h)
        .rounded_sm()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(add_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st_add.update(cx, |s, cx| {
                s.store.summary_expand.live_views_collapsed = false;
                if s.store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::LiveView)
                {
                    s.store.summary_expand.quick_add_target = None;
                } else {
                    s.store.summary_expand.quick_add_target = Some(SummaryQuickAddTarget::LiveView);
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
        .id("summary-sec-live-views")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(collapsible_section_header_row(
            "summary-sec-live-views-toggle",
            SummarySectionKind::LiveViews,
            collapsed,
            LucideIcon::Globe,
            tr(locale, "Live views", "实时视图"),
            count_badge,
            Some(add_btn),
            app_state,
            locale,
            palette,
        ));

    if !collapsed {
        let mut body = v_flex().w_full().min_w_0().gap_0p5();
        if adding {
            body = body.child(render_inline_quick_add(
                app_state,
                quick_add_input,
                SummaryQuickAddTarget::LiveView,
                locale,
                palette,
            ));
        }

        let limit = if expanded {
            budget.expanded_limit.max(rows.len())
        } else {
            budget.preview_limit.max(2)
        };
        let hidden_count = rows.len().saturating_sub(limit);
        for row in rows.into_iter().take(limit) {
            let st_open = app_state.clone();
            let st_rm = app_state.clone();
            let id_open = row.id.clone();
            let id_rm = row.id.clone();
            let open_tip = if row.is_viewing {
                tr(locale, "Click to collapse right-dock Web panel", "点击收起右侧网页视图")
            } else {
                tr(locale, "Click to open in right-dock Web panel", "点击在右侧网页视图中打开")
            };
            let rm_tip = tr(locale, "Remove from live views", "从实时视图移除");
            let action_label = if row.is_viewing {
                tr(locale, "Viewing", "查看中")
            } else {
                tr(locale, "Open", "打开")
            };
            let dot_color = match row.health {
                LiveViewHealth::Online => palette.success,
                LiveViewHealth::Checking => palette.accent,
                LiveViewHealth::Offline => palette.text_muted.opacity(0.45),
                LiveViewHealth::Unknown => {
                    if row.is_viewing {
                        palette.status_running
                    } else {
                        palette.text_muted
                    }
                }
            };

            body = body.child(
                h_flex()
                    .id(ElementId::Name(format!("sum-live-view-open-{}", row.id).into()))
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .when(row.is_viewing, |r| r.bg(palette.accent_soft))
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .tooltip(move |window, cx| Tooltip::new(open_tip).build(window, cx))
                    .on_click(move |_, _, cx| {
                        st_open.update(cx, |s, cx| {
                            s.store.toggle_live_view_in_web_dock(&id_open);
                            cx.notify();
                        });
                    })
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
                            .child(
                                div()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(row.title),
                            )
                            .when(!row.subtitle.is_empty(), |col| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_secondary)
                                        .child(row.subtitle),
                                )
                            })
                            .child(
                                div()
                                    .truncate()
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(row.url),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(if row.is_viewing {
                                        palette.bg_surface
                                    } else {
                                        palette.bg_row_hover
                                    })
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(if row.is_viewing {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(
                                        Icon::new(if row.is_viewing {
                                            LucideIcon::Eye
                                        } else {
                                            LucideIcon::ExternalLink
                                        })
                                        .size(palette.icon(10.5))
                                        .text_color(if row.is_viewing {
                                            palette.accent
                                        } else {
                                            palette.text_muted
                                        }),
                                    )
                                    .child(action_label),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("sum-live-view-remove-{}", row.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .size(palette.controls.compact_h)
                                    .rounded_sm()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_row_active))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(rm_tip).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_rm.update(cx, |s, cx| {
                                            s.store.remove_live_view(&id_rm);
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    })
                                    .child(
                                        Icon::new(LucideIcon::X)
                                            .size(palette.icon(10.5))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    )
                    .test_support(),
            );
        }

        if hidden_count > 0 || (expanded && total > budget.preview_limit.max(2)) {
            let st_exp = app_state.clone();
            let toggle_label = if expanded {
                tr(locale, "Show less", "收起").to_owned()
            } else {
                match locale {
                    Locale::EnUs => format!("See all ({total})"),
                    Locale::ZhCn => format!("查看全部 ({total})"),
                }
            };
            body = body.child(
                h_flex()
                    .id("sum-live-views-expand")
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .items_center()
                    .justify_between()
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        st_exp.update(cx, |s, cx| {
                            s.store
                                .summary_expand
                                .toggle_section_expanded(SummarySectionKind::LiveViews);
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child(toggle_label),
                    )
                    .test_support(),
            );
        }

        sec = sec.child(motion::animate_expand_reveal(
            body,
            ElementId::Name(format!("anim-sum-live-views-{expanded}").into()),
        ));
    }

    Some(sec.test_support().into_any_element())
}
