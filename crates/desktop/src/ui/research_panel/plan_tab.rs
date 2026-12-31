//! `Plan` sub-tab of `RightDockTab::Research`: live sub-question task tree and Tier-2
//! `FrontierMatrix` coverage / closed-boundary counters.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    div,
};

use crate::domain::{ResearchTier, TaskStepStatus};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, ResearchPanelSnapshot, ResearchSubTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, empty_state, inline_label, status_label,
    style_flat_section, style_surface_card,
};

use super::metric_cell;

pub(super) fn render_plan_tab(
    app_state: &Entity<AppState>,
    snapshot: &ResearchPanelSnapshot,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let tier = store.active_research_tier();
    let tasks = store
        .active_thread_id
        .as_ref()
        .and_then(|tid| store.thread_tasks.get(tid))
        .cloned()
        .unwrap_or_default();
    let f = snapshot.frontier;
    let st_open_sources = app_state.clone();
    let st_open_report = app_state.clone();

    let completed_tasks = tasks
        .iter()
        .filter(|t| t.status == TaskStepStatus::Completed)
        .count();

    v_flex()
        .id("research-plan-scroll")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_3()
        .gap_4()
        .child(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            inline_label(
                                tr(locale, "Coverage", "覆盖度"),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary),
                        )
                        .when(snapshot.has_report(), |row| {
                            row.child(
                                action_button(
                                    "research-plan-open-report",
                                    tr(locale, "Open report", "查看报告"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::FileText))
                                .on_click(move |_, _, cx| {
                                    st_open_report.update(cx, |s, cx| {
                                        s.store.research_ui.sub_tab = ResearchSubTab::Report;
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                .child(
                    style_surface_card(
                        h_flex().w_full().min_w_0().overflow_hidden(),
                        palette,
                    )
                    .child(metric_cell(
                        tr(locale, "Frontier", "覆盖维度"),
                        format!("{}/{}", f.covered, f.total),
                        palette.accent,
                        false,
                        palette,
                    ))
                    .child(metric_cell(
                        tr(locale, "Closed", "已闭合边界"),
                        f.closed_boundaries.to_string(),
                        palette.text_primary,
                        true,
                        palette,
                    ))
                    .child(metric_cell(
                        tr(locale, "Sources", "去重信源"),
                        snapshot.sources.len().to_string(),
                        palette.success,
                        true,
                        palette,
                    )),
                )
                .when(
                    snapshot.verified_count > 0
                        || snapshot.contradicted_count > 0
                        || snapshot.unverified_count > 0,
                    |col| {
                        col.child(
                            style_flat_section(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .pt_2()
                                    .gap_3()
                                    .items_center()
                                    .justify_between(),
                                palette,
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_3()
                                    .child(status_label(
                                        format!(
                                            "{} {}",
                                            tr(locale, "Verified", "已核验"),
                                            snapshot.verified_count
                                        ),
                                        palette.text_secondary,
                                        palette.success,
                                        palette,
                                    ))
                                    .child(status_label(
                                        format!(
                                            "{} {}",
                                            tr(locale, "Contradicted", "冲突"),
                                            snapshot.contradicted_count
                                        ),
                                        if snapshot.contradicted_count > 0 {
                                            palette.warning
                                        } else {
                                            palette.text_muted
                                        },
                                        if snapshot.contradicted_count > 0 {
                                            palette.warning
                                        } else {
                                            palette.text_muted
                                        },
                                        palette,
                                    ))
                                    .child(status_label(
                                        format!(
                                            "{} {}",
                                            tr(locale, "Unverified", "未核验"),
                                            snapshot.unverified_count
                                        ),
                                        palette.text_muted,
                                        palette.text_muted,
                                        palette,
                                    )),
                            )
                            .child(
                                action_button(
                                    "research-plan-open-sources",
                                    tr(locale, "Inspect", "查看"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_open_sources.update(cx, |s, cx| {
                                        s.store.research_ui.sub_tab = ResearchSubTab::Sources;
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                    },
                ),
        )
        .when_some(snapshot.verification_summary.clone(), |col, summary| {
            col.child(
                style_flat_section(v_flex().pt_3().gap_1p5(), palette)
                    .child(
                        inline_label(
                            tr(locale, "Citation audit", "引用核验"),
                            palette.fonts.xs,
                            palette,
                        )
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_primary)
                            .child(summary),
                    ),
            )
        })
        .child(
            style_flat_section(v_flex().pt_3().gap_2(), palette)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .child(
                            inline_label(
                                tr(locale, "Sub-questions", "子问题进度"),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary),
                        )
                        .when(!tasks.is_empty(), |row| {
                            row.child(
                                inline_label(
                                    format!("{completed_tasks}/{}", tasks.len()),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .text_color(palette.text_muted),
                            )
                        }),
                )
                .when(tasks.is_empty(), |col| {
                    col.child(empty_state(match tier {
                        ResearchTier::Fast => tr(
                            locale,
                            "Fast Research runs concurrent search and delivers cited results inline.",
                            "快速研究直接并发检索并在对话流内输出带引用的结论。",
                        ),
                        ResearchTier::Deep => tr(
                            locale,
                            "Sub-question tasks and Frontier coverage populate here as research waves run.",
                            "多波次深度研究启动后，子问题树与覆盖维度将在此实时更新。",
                        ),
                        ResearchTier::Off => tr(
                            locale,
                            "Use /quick-research or /deep-research in the composer to start a research workflow.",
                            "在输入框中输入 /quick-research 或 /deep-research 即可启动研究流程。",
                        ),
                    }))
                })
                .children(tasks.into_iter().map(|task| {
                    let (icon, icon_color) = match task.status {
                        TaskStepStatus::Completed => (LucideIcon::CircleCheck, palette.success),
                        TaskStepStatus::InProgress => (LucideIcon::Activity, palette.accent),
                        TaskStepStatus::Pending => (LucideIcon::Clock, palette.text_muted),
                    };
                    h_flex()
                        .id(ElementId::Name(format!("research-plan-task-{}", task.id).into()))
                        .w_full()
                        .min_w_0()
                        .py_2()
                        .px_1()
                        .gap_2()
                        .items_start()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div().pt_0p5().flex_shrink_0().child(
                                Icon::new(icon)
                                    .size(palette.controls.icon_sm)
                                    .text_color(icon_color),
                            ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(task.title),
                                )
                                .when(!task.detail.trim().is_empty(), |c| {
                                    c.child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(task.detail),
                                    )
                                }),
                        )
                        .test_support()
                })),
        )
}
