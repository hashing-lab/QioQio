use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::RightDockTab;
use crate::state::{AppState, IntegrationsTab, PrimaryMode};
use crate::theme::T3Palette;

/// T3 Code-inspired `Open a surface` right-pane launcher (Image 4):
/// clean centered list of workspace surfaces with single-letter `kbd` badges.
pub fn render_surface_picker(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    _window: &mut Window,
    _cx: &App,
) -> impl IntoElement {
    let entries: [(&str, LucideIcon, &str, &str); 8] = [
        ("diff", LucideIcon::Diff, "Diff", "D"),
        ("tree", LucideIcon::GitBranch, "Event Tree & Blackboard", "E"),
        ("terminal", LucideIcon::Terminal, "Terminal", "T"),
        ("pr", LucideIcon::GitPullRequest, "Pull request", "P"),
        ("dev", LucideIcon::Bug, "Developer panel", "V"),
        ("welcome", LucideIcon::Sparkles, "Welcome setup", "W"),
        ("browser", LucideIcon::Globe, "Browser preview", "B"),
        ("settings", LucideIcon::Settings, "Settings", ","),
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
                        .child("Open a surface"),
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
                                        "tree" => {
                                            s.store.right_dock_tab = RightDockTab::SessionTree;
                                        }
                                        "terminal" => s.store.terminal_open = true,
                                        "pr" => s.store.git_modal_open = true,
                                        "dev" => {
                                            s.store.right_dock_tab = RightDockTab::DevPanel;
                                            s.store.refresh_db_stats();
                                        }
                                        "welcome" => s.store.onboarding_open = true,
                                        "browser" => {
                                            s.store.primary_mode = PrimaryMode::Integrations;
                                            s.store.integrations_tab = IntegrationsTab::Browser;
                                        }
                                        "settings" => {
                                            s.store.primary_mode = PrimaryMode::Settings;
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
