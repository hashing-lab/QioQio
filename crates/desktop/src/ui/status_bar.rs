use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::RightDockTab;
use crate::i18n::{LanguagePreference, Locale, UiText, t};
use crate::state::{AppState, PrimaryMode};
use crate::theme::{T3Palette, apply_t3_theme};
use crate::ui::motion;

/// Orca-inspired 28px global bottom status bar:
/// - Left: Settings (`rail-mode-Settings`), live `qioqiod` Gateway pill (`sb-status-gw`),
///   1-click Language toggle (`sb-status-lang`), 1-click Theme toggle (`sb-status-theme`)
/// - Right: active thread context percentage, workspace branch/agent indicator,
///   and 1-click `Dev` Mock Drawer toggle (`sb-status-dev`) preserving fast iteration.
pub fn render_status_bar(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let radii = window_corner_radii(window, cx);
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let primary_mode = store.primary_mode;
    let gw_live = store.http_client.gateway_config().is_some();
    let dev_open = store.right_dock_open && store.right_dock_tab == RightDockTab::DevPanel;
    let theme_mode = store.config.theme_mode;

    let (ctx_pct, branch_label) = store
        .active_thread()
        .map(|th| (th.context_percent(), th.workspace_strategy.short_badge()))
        .unwrap_or((0, "local".to_owned()));
    let active_agent = store.active_agent_backend.short_label();

    let st_settings = app_state.clone();
    let st_gw = app_state.clone();
    let st_lang = app_state.clone();
    let st_theme = app_state.clone();
    let st_dev = app_state.clone();

    h_flex()
        .id("global-status-bar")
        .w_full()
        .h(px(28.0))
        .flex_shrink_0()
        .px_2p5()
        .items_center()
        .justify_between()
        .bg(palette.bg_sidebar)
        .border_t_1()
        .border_color(palette.border_subtle)
        .rounded_bl(radii.bottom_left)
        .rounded_br(radii.bottom_right)
        .test_support()
        // Left: Settings · GW status · Language · Theme
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    h_flex()
                        .id("rail-mode-Settings")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .rounded_sm()
                        .bg(if primary_mode == PrimaryMode::Settings {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_settings.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Settings;
                                s.store.settings_open = false;
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Settings)
                                .size(palette.icon(12.5))
                                .text_color(if primary_mode == PrimaryMode::Settings {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(if primary_mode == PrimaryMode::Settings {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                })
                                .child(t(locale, UiText::ModeSettings)),
                        )
                        .test_support(),
                )
                .child(div().w(px(1.0)).h(px(12.0)).bg(palette.border_subtle))
                .child(
                    h_flex()
                        .id("sb-status-gw")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_1p5()
                        .gap_1p5()
                        .items_center()
                        .rounded_sm()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_gw.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Resources;
                                s.store.resources_tab = crate::state::ResourcesTab::Providers;
                                s.scan_local_credentials(cx);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_providers(cx);
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(if gw_live {
                            motion::animate_pulse(
                                div().size(px(6.0)).rounded_full().bg(palette.success),
                                "anim-gw-dot-live",
                                0.55,
                                2000,
                            )
                            .into_any_element()
                        } else {
                            div()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(palette.text_muted)
                                .into_any_element()
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(if gw_live {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted
                                })
                                .child(if gw_live {
                                    t(locale, UiText::StatusGwOnline)
                                } else {
                                    t(locale, UiText::StatusGwOffline)
                                }),
                        )
                        .test_support(),
                )
                .child(div().w(px(1.0)).h(px(12.0)).bg(palette.border_subtle))
                .child(
                    h_flex()
                        .id("sb-status-lang")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .rounded_sm()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(match locale {
                                Locale::EnUs => "Switch to 简体中文",
                                Locale::ZhCn => "Switch to English",
                            })
                            .build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            st_lang.update(cx, |s, cx| {
                                let next = match s.store.active_locale() {
                                    Locale::EnUs => LanguagePreference::ZhCn,
                                    Locale::ZhCn => LanguagePreference::EnUs,
                                };
                                s.store.config.language = next;
                                s.store.save_config();
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Globe)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(match locale {
                                    Locale::EnUs => "EN",
                                    Locale::ZhCn => "中文",
                                }),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("sb-status-theme")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_1p5()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(format!("Theme: {}", theme_mode.label())).build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let next = st_theme.update(cx, |s, cx| {
                                s.store.toggle_theme();
                                let m = s.store.config.theme_mode;
                                cx.notify();
                                m
                            });
                            apply_t3_theme(next, cx);
                        })
                        .child(
                            Icon::new(if palette.is_dark {
                                LucideIcon::Moon
                            } else {
                                LucideIcon::Sun
                            })
                            .size(palette.icon(12.0))
                            .text_color(palette.text_muted),
                        )
                        .test_support(),
                ),
        )
        // Right: context ring % · branch · active agent · Dev mock toggle
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .when(primary_mode == PrimaryMode::Workspace, |row| {
                    row.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(format!("{ctx_pct}% ctx")),
                    )
                    .child(div().w(px(1.0)).h(px(12.0)).bg(palette.border_subtle))
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(format!("{branch_label} · {active_agent}")),
                    )
                    .child(div().w(px(1.0)).h(px(12.0)).bg(palette.border_subtle))
                })
                .child(
                    h_flex()
                        .id("sb-status-dev")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .rounded_sm()
                        .bg(if dev_open {
                            palette.warning_soft
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new("Toggle Developer Mock & Inspector Drawer (Ctrl+Shift+D)")
                                .build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            st_dev.update(cx, |s, cx| {
                                s.store.dev_mock_mode = true;
                                if s.store.primary_mode != PrimaryMode::Workspace {
                                    s.store.primary_mode = PrimaryMode::Workspace;
                                    s.store.right_dock_open = true;
                                    s.store.right_dock_tab = RightDockTab::DevPanel;
                                } else {
                                    s.store.toggle_right_dock(RightDockTab::DevPanel);
                                }
                                if s.store.right_dock_open {
                                    s.store.refresh_db_stats();
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Bug)
                                .size(palette.icon(12.0))
                                .text_color(if dev_open {
                                    palette.warning
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(if dev_open {
                                    palette.warning
                                } else {
                                    palette.text_muted
                                })
                                .child(t(locale, UiText::StatusDev)),
                        )
                        .test_support(),
                ),
        )
}
