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
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label};

use super::metric_pill;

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
                        .items_center()
                        .justify_between()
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
                                    tr(locale, "Open Report", "查看报告"),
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
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(metric_pill(
                            tr(locale, "Frontier", "覆盖维度"),
                            format!("{}/{}", f.covered, f.total),
                            palette.accent,
                            palette,
                        ))
                        .child(metric_pill(
                            tr(locale, "Closed", "已闭合边界"),
                            f.closed_boundaries.to_string(),
                            palette.text_primary,
                            palette,
                        ))
                        .child(metric_pill(
                            tr(locale, "Sources", "去重信源"),
                            snapshot.sources.len().to_string(),
                            palette.success,
                            palette,
                        )),
                )
                .when(
                    snapshot.verified_count > 0
                        || snapshot.contradicted_count > 0
                        || snapshot.unverified_count > 0,
                    |col| {
                        col.child(
                            h_flex()
                                .w_full()
                                .p_2p5()
                                .gap_3()
                                .items_center()
                                .justify_between()
                                .rounded_lg()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            inline_label(
                                                format!(
                                                    "{} {}",
                                                    tr(locale, "Verified", "已核验"),
                                                    snapshot.verified_count
                                                ),
                                                palette.fonts.micro,
                                                palette,
                                            )
                                            .text_color(palette.success),
                                        )
                                        .child(
                                            inline_label(
                                                format!(
                                                    "{} {}",
                                                    tr(locale, "Contradicted", "冲突"),
                                                    snapshot.contradicted_count
                                                ),
                                                palette.fonts.micro,
                                                palette,
                                            )
                                            .text_color(if snapshot.contradicted_count > 0 {
                                                palette.warning
                                            } else {
                                                palette.text_muted
                                            }),
                                        )
                                        .child(
                                            inline_label(
                                                format!(
                                                    "{} {}",
                                                    tr(locale, "Unverified", "未核验"),
                                                    snapshot.unverified_count
                                                ),
                                                palette.fonts.micro,
                                                palette,
                                            )
                                            .text_color(palette.text_muted),
                                        ),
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
                v_flex()
                    .p_2p5()
                    .gap_1()
                    .rounded_lg()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        inline_label(
                            tr(locale, "M08 Citation Audit", "M08 引用核验"),
                            palette.fonts.micro,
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
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            inline_label(
                                tr(locale, "Sub-Questions", "子问题进度"),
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
                    col.child(
                        v_flex()
                            .p_3()
                            .gap_1()
                            .rounded_lg()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(match tier {
                                        ResearchTier::Fast => tr(
                                            locale,
                                            "Fast Research runs concurrent search directly and delivers cited results inline.",
                                            "快速研究直接并发检索并在对话流内输出带引用的结论。",
                                        ),
                                        ResearchTier::Deep => tr(
                                            locale,
                                            "Sub-question tasks and Frontier cells will populate live as research waves run.",
                                            "多波次深度研究启动后，子问题树与 Frontier 维度将在此实时更新。",
                                        ),
                                        ResearchTier::Off => tr(
                                            locale,
                                            "Select Fast Research or Deep Research in the Composer to begin a research workflow.",
                                            "在输入框工具栏选择「快速研究」或「深度研究」即可启动研究流程。",
                                        ),
                                    }),
                            ),
                    )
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
                        .p_2()
                        .gap_2()
                        .items_start()
                        .rounded_lg()
                        .bg(palette.bg_surface)
                        .border_1()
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
