use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{RightDockTab, ThemePreference};
use crate::i18n::{LanguagePreference, Locale, UiText, t, tr};
use crate::state::{AppState, PrimaryMode};
use crate::theme::{DesktopPalette, apply_desktop_theme_resolved};
use crate::ui::controls::inline_label;
use crate::ui::motion;
use crate::ui::popover::FloatingPopover;

/// Restrained 29px global bottom status bar:
/// - Left: Local service online dot (`sb-status-gw`), 4-palette Theme menu (`sb-status-theme`),
///   silent Language toggle (`sb-status-lang`)
/// - Right: conditional Dev drawer toggle (`sb-status-dev`) — avoids duplicating the Agent
///   switcher and Context ring already displayed directly above in the Composer toolbar.
pub fn render_status_bar(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let radii = window_corner_radii(window, cx);
    let system_is_dark = matches!(
        window.appearance(),
        gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
    );
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let scenario_badge = store.active_thread()
        .and_then(|thread| thread.scenario_id.as_deref())
        .filter(|id| *id != crate::domain::DEFAULT_DESKTOP_SCENARIO_ID)
        .map(|id| format!("[{}]", crate::domain::scenario_short_badge(id, locale)));
    let gw_live = store.http_client.gateway_config().is_some();
    let silent_upgrading = store.runtime_consistency_silent_upgrading;
    let workspace_storage_error = store.workspace_storage_error.clone();
    let dev_open = store.right_dock_open && store.right_dock_tab == RightDockTab::DevPanel;
    let show_dev_entry = store.is_dev_mode() || dev_open;
    let theme_mode = store.config.theme_mode;
    let resolved_theme = theme_mode.resolve(system_is_dark);

    let st_gw = app_state.clone();
    let st_lang = app_state.clone();
    let st_dev = app_state.clone();

    let theme_popover =
        build_status_theme_popover(app_state, theme_mode, resolved_theme, system_is_dark, *palette, locale);

    h_flex()
        .id("global-status-bar")
        .w_full()
        .h(px(30.0))
        .flex_shrink_0()
        .px_3()
        .items_center()
        .justify_between()
        .bg(palette.bg_sidebar)
        .border_t_1()
        .border_color(palette.border_subtle)
        .rounded_bl(radii.bottom_left)
        .rounded_br(radii.bottom_right)
        .test_support()
        // Left: GW status · Theme menu · Language
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    h_flex()
                        .id("sb-status-gw")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_2()
                        .gap_1p5()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_gw.update(cx, |s, cx| {
                                s.store.resources_tab = crate::state::ResourcesTab::Providers;
                                s.store.navigate_to_settings_tab(
                                    crate::state::SettingsTab::ModelProviders,
                                    0.0,
                                    false,
                                );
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
                            inline_label(
                                if gw_live {
                                    t(locale, UiText::StatusServiceOnline)
                                } else {
                                    t(locale, UiText::StatusServiceOffline)
                                },
                                palette.fonts.micro,
                                palette,
                            )
                            .text_color(palette.text_secondary),
                        )
                        .test_support(),
                )
                .child(
                    div()
                        .w(px(1.0))
                        .h(px(11.0))
                        .bg(palette.border_subtle),
                )
                .child(theme_popover)
                .child(
                    div()
                        .w(px(1.0))
                        .h(px(11.0))
                        .bg(palette.border_subtle),
                )
                .child(
                    h_flex()
                        .id("sb-status-lang")
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(match locale {
                                Locale::EnUs => "Switch to 简体中文",
                                Locale::ZhCn => "切换为 English",
                            })
                            .build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            st_lang.update(cx, |s, cx| {
                                let next = match s.store.active_locale() {
                                    Locale::EnUs => LanguagePreference::ZhCn,
                                    Locale::ZhCn => LanguagePreference::EnUs,
                                };
                                s.store.set_language(next);
                                cx.notify();
                            });
                        })
                        .child(
                            inline_label(
                                match locale {
                                    Locale::EnUs => "English",
                                    Locale::ZhCn => "简体中文",
                                },
                                palette.fonts.micro,
                                palette,
                            )
                            .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .when_some(workspace_storage_error, |row, detail| {
                    row.child(
                        h_flex()
                            .id("workspace-storage-error")
                            .h(px(22.0))
                            .px_1p5()
                            .items_center()
                            .text_color(palette.danger)
                            .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                            .child(inline_label(
                                tr(locale, "Workspace storage unavailable", "工作区存储不可用"),
                                palette.fonts.micro,
                                palette,
                            ))
                            .test_support(),
                    )
                })
                .when(silent_upgrading, |row| {
                    row.child(
                        h_flex()
                            .id("sb-status-syncing")
                            .h(px(22.0))
                            .px_1p5()
                            .gap_1()
                            .items_center()
                            .rounded_sm()
                            .child(
                                Icon::new(LucideIcon::RefreshCw)
                                    .size(palette.icon(11.0))
                                    .text_color(palette.accent),
                            )
                            .child(
                                inline_label(
                                    tr(
                                        locale,
                                        "Updating components…",
                                        "正在自动更新组件…",
                                    ),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .text_color(palette.text_muted),
                            )
                            .test_support(),
                    )
                }),
        )
        // Right: conditional Dev drawer toggle
        .child(
            h_flex()
                .items_center()
                .gap_3()
                .when_some(scenario_badge, |row, badge| {
                    row.child(
                        div().id("sb-session-scenario").test_support().child(
                            inline_label(badge, palette.fonts.micro, palette)
                                .text_color(palette.text_secondary),
                        ),
                    )
                })
                .when(show_dev_entry, |row| {
                    row.child(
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
                                Tooltip::new(tr(
                                    locale,
                                    "Toggle Developer Mock & Inspector Drawer (Ctrl+Shift+D)",
                                    "切换开发者调试与检查抽屉 (Ctrl+Shift+D)",
                                ))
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
                                inline_label(
                                    t(locale, UiText::StatusDev),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .text_color(if dev_open {
                                    palette.warning
                                } else {
                                    palette.text_muted
                                }),
                            )
                            .test_support(),
                    )
                }),
        )
}

fn build_status_theme_popover(
    app_state: &Entity<AppState>,
    current_pref: ThemePreference,
    resolved: crate::domain::ResolvedTheme,
    system_is_dark: bool,
    palette: DesktopPalette,
    locale: Locale,
) -> FloatingPopover {
    let st_open = app_state.clone();
    let trigger = Button::new("sb-status-theme")
        .ghost()
        .with_size(gpui_kit::component::Size::Small)
        .rounded(ButtonRounded::Size(palette.controls.radius_sm))
        .h(px(22.0))
        .px_1p5()
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    Icon::new(if palette.is_dark {
                        LucideIcon::Moon
                    } else {
                        LucideIcon::Sun
                    })
                    .size(palette.icon(12.0))
                    .text_color(palette.text_muted),
                )
                .child(
                    inline_label(
                        resolved.label_for(locale),
                        palette.fonts.micro,
                        &palette,
                    )
                    .text_color(palette.text_muted),
                ),
        );

    let items: [(&str, ThemePreference, String); 5] = [
        (
            "light",
            ThemePreference::Light,
            t(locale, UiText::SettingsThemeClassicLight).to_owned(),
        ),
        (
            "night",
            ThemePreference::Dark,
            t(locale, UiText::SettingsThemeClassicNight).to_owned(),
        ),
        (
            "cream",
            ThemePreference::QioQioCream,
            "QioQio Cream".to_owned(),
        ),
        (
            "midnight",
            ThemePreference::QioQioMidnight,
            "QioQio Midnight".to_owned(),
        ),
        (
            "system",
            ThemePreference::System,
            format!("QioQio · {}", t(locale, UiText::SettingsThemeSystem)),
        ),
    ];

    FloatingPopover::new("sb-theme-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(8.0))
        .trigger(trigger)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            crate::ui::motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("theme-menu")
                        .w(px(214.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .children(items.iter().map(|(slug, pref, label)| {
                            let selected = current_pref == *pref;
                            let st = st_open.clone();
                            let pop_close = pop.clone();
                            let target_pref = *pref;
                            h_flex()
                                .id(ElementId::Name(format!("theme-menu-{slug}").into()))
                                .cursor_pointer()
                                .min_h(palette.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .items_center()
                                .justify_between()
                                .bg(if selected {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.set_theme_mode(target_pref);
                                        cx.notify();
                                    });
                                    apply_desktop_theme_resolved(
                                        target_pref.resolve(system_is_dark),
                                        cx,
                                    );
                                    pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    inline_label(label.clone(), palette.fonts.xs, &palette)
                                        .font_weight(if selected {
                                            gpui_kit::FontWeight::MEDIUM
                                        } else {
                                            gpui_kit::FontWeight::NORMAL
                                        })
                                        .text_color(if selected {
                                            palette.text_primary
                                        } else {
                                            palette.text_secondary
                                        }),
                                )
                                .when(selected, |row| {
                                    row.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(palette.icon(13.0))
                                            .text_color(palette.accent),
                                    )
                                })
                                .test_support()
                        }))
                        .test_support(),
                    &palette,
                ),
                "anim-sb-theme-popover",
                Placement::Top,
            )
        })
}
