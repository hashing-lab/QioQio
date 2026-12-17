//! Modular Right-Dock Research surface (`RightDockTab::Research`):
//! segmented `Plan | Sources | Report` tabs, non-blocking browser challenge strip,
//! live Blackboard + disk artifact projection, and full-workspace reader support.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::state::{
    AppState, ResearchChallengeNotice, ResearchSubTab,
};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, inline_label,
    segmented_control,
};

mod plan_tab;
mod report_tab;
mod sources_tab;

use plan_tab::render_plan_tab;
use report_tab::render_report_tab;
use sources_tab::render_sources_tab;

/// Renders the full-height `RightDockTab::Research` surface (`Plan | Sources | Report`).
pub fn render_research_panel(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    expanded: bool,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let sub_tab = store.research_ui.sub_tab;
    let tier = store.active_research_tier();
    let snapshot = store.active_research_snapshot();
    let challenges = store.active_research_challenges();
    let st_sub = app_state.clone();
    let st_refresh = app_state.clone();

    let source_label = if snapshot.sources.is_empty() {
        ResearchSubTab::Sources.label_for(locale).to_owned()
    } else {
        format!(
            "{} ({})",
            ResearchSubTab::Sources.label_for(locale),
            snapshot.sources.len()
        )
    };
    let options = vec![
        SegmentedOption {
            id: ElementId::Name("research-subtab-plan".into()),
            label: ResearchSubTab::Plan.label_for(locale).into(),
            icon: None,
        },
        SegmentedOption {
            id: ElementId::Name("research-subtab-sources".into()),
            label: source_label.into(),
            icon: None,
        },
        SegmentedOption {
            id: ElementId::Name("research-subtab-report".into()),
            label: ResearchSubTab::Report.label_for(locale).into(),
            icon: None,
        },
    ];
    let selected_idx = match sub_tab {
        ResearchSubTab::Plan => 0,
        ResearchSubTab::Sources => 1,
        ResearchSubTab::Report => 2,
    };

    v_flex()
        .id("research-panel-root")
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(palette.bg_canvas)
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(palette.bg_sidebar)
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(segmented_control(
                    "research-subtab-seg",
                    options,
                    selected_idx,
                    ControlSize::Compact,
                    palette,
                    move |idx, _window, cx| {
                        let next = match idx {
                            0 => ResearchSubTab::Plan,
                            1 => ResearchSubTab::Sources,
                            _ => ResearchSubTab::Report,
                        };
                        st_sub.update(cx, |s, cx| {
                            s.store.research_ui.sub_tab = next;
                            s.store.research_ui.invalidate();
                            cx.notify();
                        });
                    },
                ))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .when(tier.is_active(), |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(palette.accent_soft)
                                    .child(
                                        inline_label(
                                            tier.trigger_label_for(locale),
                                            palette.fonts.micro,
                                            palette,
                                        )
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent),
                                    ),
                            )
                        })
                        .child(
                            icon_button(
                                "research-refresh-btn",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Refresh research state", "刷新研究状态"))
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.store.blackboard_ui.invalidate();
                                    s.store.research_ui.invalidate();
                                    s.refresh_local_blackboard(cx);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .when(!challenges.is_empty(), |col| {
            col.child(render_challenge_notices(
                app_state,
                &challenges,
                palette,
                locale,
                "research-dock",
            ))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(match sub_tab {
                    ResearchSubTab::Plan => {
                        render_plan_tab(app_state, &snapshot, palette, locale, cx).into_any_element()
                    }
                    ResearchSubTab::Sources => {
                        render_sources_tab(app_state, search_input, &snapshot, palette, locale, cx)
                            .into_any_element()
                    }
                    ResearchSubTab::Report => {
                        render_report_tab(app_state, &snapshot, expanded, palette, locale, cx)
                            .into_any_element()
                    }
                }),
        )
        .test_support()
}

/// Renders quiet dismissible notice strips when a browser research task encounters CAPTCHA /
/// login verification (`human_action_required`) and falls back automatically.
pub fn render_challenge_notices(
    app_state: &Entity<AppState>,
    notices: &[ResearchChallengeNotice],
    palette: &DesktopPalette,
    locale: Locale,
    id_prefix: &'static str,
) -> AnyElement {
    v_flex()
        .w_full()
        .px_3()
        .py_1p5()
        .gap_1p5()
        .children(notices.iter().map(|notice| {
            let dismiss_id = notice.id.clone();
            let open_url = notice.url.clone();
            let st_dismiss = app_state.clone();
            h_flex()
                .id(ElementId::Name(format!("{id_prefix}-challenge-{}", notice.id).into()))
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded_lg()
                .bg(palette.warning_soft)
                .border_1()
                .border_color(palette.warning.opacity(0.32))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::ShieldAlert)
                                .size(palette.controls.icon_sm)
                                .text_color(palette.warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Target site requested browser verification; fallback source used or open in browser to complete.",
                                    "目标站点触发浏览器人机验证，已自动切换备用信源，或点击打开浏览器手动完成。",
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .when_some(open_url, |row, url| {
                            let btn_id = ElementId::Name(
                                format!("{id_prefix}-challenge-open-{}", notice.id).into(),
                            );
                            row.child(
                                action_button(
                                    btn_id,
                                    tr(locale, "Open", "打开"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&url);
                                }),
                            )
                        })
                        .child(
                            icon_button(
                                ElementId::Name(
                                    format!("{id_prefix}-challenge-dismiss-{}", notice.id).into(),
                                ),
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Dismiss", "关闭提示"))
                            .on_click(move |_, _, cx| {
                                let id = dismiss_id.clone();
                                st_dismiss.update(cx, |s, cx| {
                                    s.store.dismiss_research_challenge(&id);
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .test_support()
        }))
        .into_any_element()
}

pub(super) fn metric_pill(
    label: &str,
    value: String,
    accent: gpui_kit::Hsla,
    palette: &DesktopPalette,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w(px(72.0))
        .p_2p5()
        .gap_0p5()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .truncate()
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fonts.lg)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(accent)
                .child(value),
        )
}
