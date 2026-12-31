use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{WebLifecycleState, WebLoadStatus, WebTabState};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{
    ControlSize, FLOATING_BUBBLE_PADDING, bubble_divider, bubble_menu_row, icon_button,
    style_floating_bubble,
};
use crate::ui::popover::FloatingPopover;
use crate::ui::shell::DesktopShell;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_web_toolbar(
    shell: &Entity<DesktopShell>,
    app_state: &Entity<AppState>,
    address_input: &Entity<InputState>,
    tab: &WebTabState,
    web_expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let tab_id = tab.id.clone();
    let has_url = !tab.url.trim().is_empty();
    let is_live = tab.lifecycle == WebLifecycleState::Live;
    let error_count = tab
        .console_entries
        .iter()
        .filter(|e| e.level.is_error_or_exception())
        .count();
    let badge_count = tab.unread_error_count.max(error_count);
    let is_static = matches!(tab.load_status, WebLoadStatus::StaticFallback);
    let has_snapshot = tab.last_snapshot_png.is_some();
    let screenshot_disabled = !has_url
        || (!has_snapshot
            && (matches!(
                tab.load_status,
                WebLoadStatus::StaticFallback | WebLoadStatus::Error { .. }
            ) || matches!(
                tab.lifecycle,
                WebLifecycleState::Dormant | WebLifecycleState::Hibernated
            )));

    let (dock_width, ui_font_size) = {
        let store = &app_state.read(cx).store;
        (store.config.right_dock_width, store.config.font_size_ui)
    };
    let collapse_secondary_strip = !web_expanded && (dock_width < 360.0 || ui_font_size >= 18.0);

    let sh_back = shell.clone();
    let id_back = tab_id.clone();
    let sh_fwd = shell.clone();
    let id_fwd = tab_id.clone();
    let sh_reload = shell.clone();
    let id_reload = tab_id.clone();
    let sh_incog = shell.clone();
    let id_incog = tab_id.clone();
    let st_quote = app_state.clone();
    let id_quote = tab_id.clone();
    let sh_shot = shell.clone();
    let id_shot = tab_id.clone();
    let st_send_con = app_state.clone();
    let id_send_con = tab_id.clone();
    let st_con_tog = app_state.clone();
    let id_con_tog = tab_id.clone();
    let st_ext = app_state.clone();
    let id_ext = tab_id.clone();
    let sh_expand = shell.clone();

    let back_tip = tr(locale, "Back", "后退");
    let fwd_tip = tr(locale, "Forward", "前进");
    let reload_tip = if tab.is_loading {
        tr(locale, "Stop loading", "停止加载")
    } else {
        tr(locale, "Reload page", "重新加载")
    };
    let incog_tip = if tab.incognito {
        tr(
            locale,
            "Incognito active · Switch to persistent profile",
            "无痕模式已启用 · 切换为持久化配置",
        )
    } else {
        tr(
            locale,
            "Persistent profile · Switch to incognito",
            "持久化配置 · 切换为无痕模式",
        )
    };
    let quote_tip = tr(locale, "Quote URL in composer", "引用 URL 到输入框");
    let shot_tip = tr(locale, "Send screenshot to composer", "发送当前网页截图到输入框");
    let send_con_tip = tr(locale, "Send console errors to composer", "发送控制台错误到输入框");
    let con_tip = tr(locale, "Toggle console drawer", "切换控制台抽屉");
    let more_tip = tr(locale, "More actions", "更多操作");
    let ext_tip = tr(locale, "Open in system browser", "在系统浏览器中打开");
    let expand_tip = if web_expanded {
        tr(locale, "Return to split view (Esc)", "返回分栏（Esc）")
    } else {
        tr(locale, "Expand to main area", "在主区域展开")
    };

    let pal = *palette;
    let is_incognito = tab.incognito;
    let zoom_factor = tab.zoom_factor;
    let zoom_pct = (zoom_factor * 100.0).round() as i32;
    let sh_more_incog = shell.clone();
    let id_more_incog = tab_id.clone();
    let sh_zoom_out = shell.clone();
    let id_zoom_out = tab_id.clone();
    let sh_zoom_reset = shell.clone();
    let id_zoom_reset = tab_id.clone();
    let sh_zoom_in = shell.clone();
    let id_zoom_in = tab_id.clone();
    let st_more_quote = app_state.clone();
    let id_more_quote = tab_id.clone();
    let sh_more_shot = shell.clone();
    let id_more_shot = tab_id.clone();
    let st_more_con = app_state.clone();
    let id_more_con = tab_id.clone();
    let st_more_ext = app_state.clone();
    let id_more_ext = tab_id;

    let more_popover = FloatingPopover::new("web-toolbar-more-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .trigger(
            icon_button(
                "web-toolbar-more",
                LucideIcon::Ellipsis,
                ControlSize::Compact,
                palette,
            )
            .accessibility_label(more_tip)
            .tooltip(more_tip),
        )
        .content(move |popover_state, _, cx| {
            let pop_entity = cx.entity();
            let _ = popover_state;
            let pop_incog = pop_entity.clone();
            let pop_quote = pop_entity.clone();
            let pop_shot = pop_entity.clone();
            let pop_con = pop_entity.clone();
            let pop_ext = pop_entity;

            let sh_i = sh_more_incog.clone();
            let id_i = id_more_incog.clone();
            let sh_z_out = sh_zoom_out.clone();
            let id_z_out = id_zoom_out.clone();
            let sh_z_rst = sh_zoom_reset.clone();
            let id_z_rst = id_zoom_reset.clone();
            let sh_z_in = sh_zoom_in.clone();
            let id_z_in = id_zoom_in.clone();
            let st_q = st_more_quote.clone();
            let id_q = id_more_quote.clone();
            let sh_s = sh_more_shot.clone();
            let id_s = id_more_shot.clone();
            let st_c = st_more_con.clone();
            let id_c = id_more_con.clone();
            let st_e = st_more_ext.clone();
            let id_e = id_more_ext.clone();

            style_floating_bubble(
                v_flex()
                    .w(px(228.0))
                    .p(px(FLOATING_BUBBLE_PADDING))
                    .gap_0p5(),
                &pal,
            )
            .child(bubble_menu_row(
                "web-more-incognito",
                Some(
                    Icon::new(if is_incognito {
                        LucideIcon::EyeOff
                    } else {
                        LucideIcon::Shield
                    })
                    .size(pal.controls.icon_sm)
                    .text_color(if is_incognito {
                        pal.accent
                    } else {
                        pal.text_secondary
                    })
                    .into_any_element(),
                ),
                tr(locale, "Incognito mode", "无痕模式"),
                None,
                None,
                is_incognito,
                None,
                &pal,
                move |window, cx| {
                    let id = id_i.clone();
                    sh_i.update(cx, |sh, cx| sh.web_toggle_incognito(&id, cx));
                    pop_incog.update(cx, |p, cx| p.dismiss(window, cx));
                },
            ))
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.text_secondary)
                            .child(tr(locale, "Zoom", "缩放")),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                icon_button(
                                    "web-more-zoom-out",
                                    LucideIcon::Minus,
                                    ControlSize::Compact,
                                    &pal,
                                )
                                .disabled(zoom_factor <= 0.51)
                                .on_click(move |_, _, cx| {
                                    let id = id_z_out.clone();
                                    sh_z_out.update(cx, |sh, cx| {
                                        sh.web_set_zoom(&id, zoom_factor - 0.1, cx);
                                    });
                                }),
                            )
                            .child(
                                div()
                                    .id("web-more-zoom-reset")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(pal.bg_row_hover))
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_primary)
                                    .child(format!("{zoom_pct}%"))
                                    .on_click(move |_, _, cx| {
                                        let id = id_z_rst.clone();
                                        sh_z_rst.update(cx, |sh, cx| {
                                            sh.web_set_zoom(&id, 1.0, cx);
                                        });
                                    }),
                            )
                            .child(
                                icon_button(
                                    "web-more-zoom-in",
                                    LucideIcon::Plus,
                                    ControlSize::Compact,
                                    &pal,
                                )
                                .disabled(zoom_factor >= 1.99)
                                .on_click(move |_, _, cx| {
                                    let id = id_z_in.clone();
                                    sh_z_in.update(cx, |sh, cx| {
                                        sh.web_set_zoom(&id, zoom_factor + 0.1, cx);
                                    });
                                }),
                            ),
                    ),
            )
            .child(bubble_divider(&pal))
            .when(has_url, |menu| {
                menu.child(bubble_menu_row(
                    "web-more-quote-url",
                    Some(
                        Icon::new(LucideIcon::Quote)
                            .size(pal.controls.icon_sm)
                            .text_color(pal.text_secondary)
                            .into_any_element(),
                    ),
                    tr(locale, "Quote URL in composer", "引用 URL 到输入框"),
                    None,
                    None,
                    false,
                    None,
                    &pal,
                    move |window, cx| {
                        let id = id_q.clone();
                        st_q.update(cx, |s, cx| {
                            let _ = s.store.quote_web_url_to_composer(&id);
                            cx.notify();
                        });
                        pop_quote.update(cx, |p, cx| p.dismiss(window, cx));
                    },
                ))
            })
            .when(!screenshot_disabled, |menu| {
                menu.child(bubble_menu_row(
                    "web-more-send-screenshot",
                    Some(
                        Icon::new(LucideIcon::Camera)
                            .size(pal.controls.icon_sm)
                            .text_color(pal.text_secondary)
                            .into_any_element(),
                    ),
                    tr(locale, "Send screenshot", "发送网页截图"),
                    None,
                    None,
                    false,
                    None,
                    &pal,
                    move |window, cx| {
                        let id = id_s.clone();
                        sh_s.update(cx, |sh, cx| sh.web_send_screenshot(&id, window, cx));
                        pop_shot.update(cx, |p, cx| p.dismiss(window, cx));
                    },
                ))
            })
            .when(error_count > 0, |menu| {
                menu.child(bubble_menu_row(
                    "web-more-send-console",
                    Some(
                        Icon::new(LucideIcon::Bug)
                            .size(pal.controls.icon_sm)
                            .text_color(pal.danger)
                            .into_any_element(),
                    ),
                    tr(locale, "Send console errors", "发送控制台错误"),
                    Some(error_count.to_string().into()),
                    None,
                    false,
                    None,
                    &pal,
                    move |window, cx| {
                        let id = id_c.clone();
                        st_c.update(cx, |s, cx| {
                            let _ = s.store.send_web_console_errors_to_composer(&id);
                            cx.notify();
                        });
                        pop_con.update(cx, |p, cx| p.dismiss(window, cx));
                    },
                ))
            })
            .when(has_url, |menu| {
                menu.child(bubble_divider(&pal)).child(bubble_menu_row(
                    "web-more-external",
                    Some(
                        Icon::new(LucideIcon::ExternalLink)
                            .size(pal.controls.icon_sm)
                            .text_color(pal.text_secondary)
                            .into_any_element(),
                    ),
                    tr(locale, "Open in system browser", "在系统浏览器中打开"),
                    None,
                    None,
                    false,
                    None,
                    &pal,
                    move |window, cx| {
                        let id = id_e.clone();
                        st_e.update(cx, |s, cx| {
                            s.store.open_web_tab_in_system_browser(&id);
                            cx.notify();
                        });
                        pop_ext.update(cx, |p, cx| p.dismiss(window, cx));
                    },
                ))
            })
        });

    v_flex()
        .id("web-toolbar")
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px_2()
        .py_1p5()
        .gap_1()
        .bg(palette.bg_sidebar)
        .border_b_1()
        .border_color(palette.border_subtle)
        // Row 1: Essential navigation + address bar + Console + More + Expand (never clips at 320px / 20px)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(
                    icon_button(
                        "web-toolbar-back",
                        LucideIcon::ArrowLeft,
                        ControlSize::Compact,
                        palette,
                    )
                    .disabled(!tab.can_go_back || !is_live || is_static)
                    .accessibility_label(back_tip)
                    .tooltip(back_tip)
                    .on_click(move |_, _, cx| {
                        let id = id_back.clone();
                        sh_back.update(cx, |sh, cx| sh.web_go_back(&id, cx));
                    }),
                )
                .child(
                    icon_button(
                        "web-toolbar-forward",
                        LucideIcon::ArrowRight,
                        ControlSize::Compact,
                        palette,
                    )
                    .disabled(!tab.can_go_forward || !is_live || is_static)
                    .accessibility_label(fwd_tip)
                    .tooltip(fwd_tip)
                    .on_click(move |_, _, cx| {
                        let id = id_fwd.clone();
                        sh_fwd.update(cx, |sh, cx| sh.web_go_forward(&id, cx));
                    }),
                )
                .child(
                    icon_button(
                        "web-toolbar-reload",
                        if tab.is_loading {
                            LucideIcon::X
                        } else {
                            LucideIcon::RotateCw
                        },
                        ControlSize::Compact,
                        palette,
                    )
                    .disabled(!has_url)
                    .accessibility_label(reload_tip)
                    .tooltip(reload_tip)
                    .on_click(move |_, _, cx| {
                        let id = id_reload.clone();
                        sh_reload.update(cx, |sh, cx| sh.web_reload_or_stop(&id, cx));
                    }),
                )
                .child(
                    div()
                        .id("web-toolbar-address")
                        .flex_1()
                        .min_w(px(72.0))
                        .child(with_input_edit_context_menu(
                            Input::new(address_input).small().cleanable(true),
                            address_input,
                            app_state,
                        ))
                        .test_support(),
                )
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            icon_button(
                                "web-toolbar-console-toggle",
                                LucideIcon::SquareTerminal,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(tab.console_drawer_open)
                            .toggled(tab.console_drawer_open)
                            .aria_expanded(tab.console_drawer_open)
                            .accessibility_label(con_tip)
                            .tooltip(con_tip)
                            .on_click(move |_, _, cx| {
                                st_con_tog.update(cx, |s, cx| {
                                    s.store.toggle_web_console_drawer(&id_con_tog);
                                    cx.notify();
                                });
                            }),
                        )
                        .when(badge_count > 0, |wrap| {
                            let badge_txt = if badge_count > 99 {
                                "99+".to_owned()
                            } else {
                                badge_count.to_string()
                            };
                            wrap.child(
                                div()
                                    .id("web-toolbar-console-badge")
                                    .absolute()
                                    .top(px(-2.0))
                                    .right(px(-2.0))
                                    .px_1()
                                    .rounded_full()
                                    .bg(palette.danger)
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.on_accent)
                                    .child(badge_txt)
                                    .test_support(),
                            )
                        }),
                )
                .child(more_popover)
                .child(
                    icon_button(
                        "web-toolbar-expand",
                        if web_expanded {
                            LucideIcon::Minimize2
                        } else {
                            LucideIcon::Maximize2
                        },
                        ControlSize::Compact,
                        palette,
                    )
                    .selected(web_expanded)
                    .toggled(web_expanded)
                    .aria_expanded(web_expanded)
                    .accessibility_label(expand_tip)
                    .tooltip(expand_tip)
                    .on_click(move |_, window, cx| {
                        sh_expand.update(cx, |sh, cx| sh.toggle_web_expanded(window, cx));
                    }),
                ),
        )
        // Row 2: Quick secondary actions at standard dock widths (collapses into More popover on ultra-narrow / large-font viewports)
        .when(!collapse_secondary_strip, |bar| {
            bar.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                icon_button(
                                    "web-toolbar-quote-url",
                                    LucideIcon::Quote,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!has_url)
                                .accessibility_label(quote_tip)
                                .tooltip(quote_tip)
                                .on_click(move |_, _, cx| {
                                    st_quote.update(cx, |s, cx| {
                                        let _ = s.store.quote_web_url_to_composer(&id_quote);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                icon_button(
                                    "web-toolbar-send-screenshot",
                                    LucideIcon::Camera,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(screenshot_disabled)
                                .accessibility_label(shot_tip)
                                .tooltip(shot_tip)
                                .on_click(move |_, window, cx| {
                                    let id = id_shot.clone();
                                    sh_shot.update(cx, |sh, cx| {
                                        sh.web_send_screenshot(&id, window, cx)
                                    });
                                }),
                            )
                            .child(
                                icon_button(
                                    "web-toolbar-send-console",
                                    LucideIcon::Bug,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(error_count == 0)
                                .accessibility_label(send_con_tip)
                                .tooltip(send_con_tip)
                                .on_click(move |_, _, cx| {
                                    st_send_con.update(cx, |s, cx| {
                                        if s.store
                                            .send_web_console_errors_to_composer(&id_send_con)
                                            .is_none()
                                        {
                                            s.store.push_toast(
                                                crate::domain::ToastLevel::Info,
                                                tr(
                                                    locale,
                                                    "No console errors to attach",
                                                    "当前没有可附带的控制台错误",
                                                ),
                                                None,
                                            );
                                        }
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                icon_button(
                                    "web-toolbar-incognito",
                                    if tab.incognito {
                                        LucideIcon::EyeOff
                                    } else {
                                        LucideIcon::Shield
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .selected(tab.incognito)
                                .toggled(tab.incognito)
                                .accessibility_label(incog_tip)
                                .tooltip(incog_tip)
                                .on_click(move |_, _, cx| {
                                    let id = id_incog.clone();
                                    sh_incog.update(cx, |sh, cx| sh.web_toggle_incognito(&id, cx));
                                }),
                            )
                            .child(
                                icon_button(
                                    "web-toolbar-external",
                                    LucideIcon::ExternalLink,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!has_url)
                                .accessibility_label(ext_tip)
                                .tooltip(ext_tip)
                                .on_click(move |_, _, cx| {
                                    st_ext.update(cx, |s, cx| {
                                        s.store.open_web_tab_in_system_browser(&id_ext);
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
        })
        .test_support()
}
