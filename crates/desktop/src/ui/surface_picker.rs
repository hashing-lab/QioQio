use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::RightDockTab;
use crate::i18n::{UiText, t, tr};
use crate::state::{AppState, IntegrationsTab, PrimaryMode};
use crate::theme::DesktopPalette;

/// `Open a surface` right-pane launcher:
/// clean centered list of workspace surfaces with single-letter `kbd` badges.
pub fn render_surface_picker(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let entries: [(&str, LucideIcon, &str, &str); 11] = [
        ("diff", LucideIcon::Diff, t(locale, UiText::HeaderDiff), "D"),
        (
            "blackboard",
            LucideIcon::Database,
            tr(locale, "Shared Blackboard", "共享黑板"),
            "K",
        ),
        (
            "fact-cloud",
            LucideIcon::Globe,
            tr(locale, "Fact Cloud", "事实云"),
            "F",
        ),
        (
            "research",
            LucideIcon::BookOpen,
            tr(locale, "Research", "研究"),
            "R",
        ),
        (
            "tree",
            LucideIcon::GitBranch,
            tr(locale, "Event Tree", "事件树"),
            "E",
        ),
        (
            "terminal",
            LucideIcon::Terminal,
            t(locale, UiText::HeaderTerminal),
            "T",
        ),
        (
            "pr",
            LucideIcon::GitPullRequest,
            tr(locale, "Pull request", "拉取请求 / Git"),
            "P",
        ),
        (
            "dev",
            LucideIcon::Bug,
            tr(locale, "Developer panel", "开发者面板"),
            "V",
        ),
        (
            "welcome",
            LucideIcon::Sparkles,
            tr(locale, "Welcome setup", "欢迎与引导"),
            "W",
        ),
        (
            "browser",
            LucideIcon::Globe,
            tr(locale, "Browser preview", "浏览器扩展"),
            "B",
        ),
        (
            "settings",
            LucideIcon::Settings,
            t(locale, UiText::ModeSettings),
            ",",
        ),
    ];

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            v_flex()
                .w(px(270.0))
                .gap_3()
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Open a surface", "打开工作面板")),
                )
                .child(v_flex().gap_1().children(entries.into_iter().map(
                    |(action, icon, label, key)| {
                        let st = app_state.clone();
                        h_flex()
                            .id(ElementId::Name(format!("surf-{action}").into()))
                            .cursor_pointer()
                            .h(px(34.0))
                            .px_2p5()
                            .rounded_lg()
                            .items_center()
                            .justify_between()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    match action {
                                        "diff" => s.store.right_dock_tab = RightDockTab::Diff,
                                        "blackboard" => {
                                            s.store.open_blackboard_panel();
                                            s.refresh_local_blackboard(cx);
                                        }
                                        "fact-cloud" => {
                                            s.open_fact_cloud_dock_live(cx);
                                        }
                                        "research" => {
                                            s.store.open_research_panel(None);
                                            s.refresh_local_blackboard(cx);
                                        }
                                        "tree" => {
                                            s.store.right_dock_tab = RightDockTab::SessionTree;
                                            s.refresh_local_blackboard(cx);
                                        }
                                        "terminal" => {
                                            s.store.terminal_open = true;
                                            s.ensure_active_terminal_pty(cx);
                                        }
                                        "pr" => s.store.git_modal_open = true,
                                        "dev" => {
                                            s.store.right_dock_tab = RightDockTab::DevPanel;
                                            s.store.refresh_db_stats();
                                        }
                                        "welcome" => s.store.onboarding_open = true,
                                        "browser" => {
                                            s.store.integrations_tab = IntegrationsTab::Browser;
                                            s.store.navigate_to_settings_tab(
                                                crate::state::SettingsTab::Extensions,
                                                0.0,
                                                false,
                                            );
                                        }
                                        "settings" => {
                                            s.store.navigate_to_mode(PrimaryMode::Settings, 0.0, false);
                                        }
                                        _ => {}
                                    }
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        Icon::new(icon)
                                            .size(palette.icon(14.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_secondary)
                                            .child(label),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w(px(20.0))
                                    .h(px(20.0))
                                    .px_1()
                                    .rounded_sm()
                                    .bg(palette.bg_surface)
                                    .border_1()
                                    .border_color(palette.border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(palette.fs(10.0))
                                    .text_color(palette.text_muted)
                                    .child(key),
                            )
                    },
                ))),
        )
}
