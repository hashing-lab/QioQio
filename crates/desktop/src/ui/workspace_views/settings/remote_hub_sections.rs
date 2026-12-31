//! Secondary cards for the simplified Desktop GPUI Remote Access surface:
//! - Connected Devices list (clean Admin-default device list with no technical IDs or role pickers)
//! - Collapsible Advanced Settings (Allowed Workspace Folders + Optional Custom Server Address)

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_daemon::PairedDeviceView;

use crate::i18n::{Locale, tr};
use crate::infra::config::DEFAULT_PUBLIC_REMOTE_URL;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{ControlSize, ControlTone, action_button, style_flat_section};

pub(super) fn render_devices_card(
    app_state: &Entity<AppState>,
    devices: Vec<PairedDeviceView>,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let st_kill = app_state.clone();
    let count = devices.len();
    v_flex()
        .w_full()
        .min_w_0()
        .pt_3p5()
        .gap_2p5()
        .map(|s| style_flat_section(s, palette))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Connected Devices", "已连接设备")),
                        )
                        .child(
                            div()
                                .px_2()
                                .py(px(1.0))
                                .rounded_full()
                                .bg(palette.bg_sidebar)
                                .text_size(palette.fonts.micro)
                                .font_family(palette.mono_font_family)
                                .text_color(palette.text_muted)
                                .child(count.to_string()),
                        ),
                )
                .when(count > 0, |row| {
                    let pal_confirm = *palette;
                    row.child(
                        action_button(
                            "set-remote-hub-kill-all",
                            tr(locale, "Remove All", "全部移除"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, window, cx| {
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            let st_confirm = st_kill.clone();
                            window.open_alert_dialog(cx, move |dialog, _, _| {
                                let st_ok = st_confirm.clone();
                                let title = match locale {
                                    Locale::ZhCn => format!("移除全部 {count} 台已连接设备？"),
                                    Locale::EnUs => {
                                        format!("Remove all {count} connected device(s)?")
                                    }
                                };
                                let detail = tr(
                                    locale,
                                    "All paired phones and browsers will be disconnected immediately and must pair again with a new QR code.",
                                    "所有已配对的手机与浏览器将立即断开连接，后续需重新扫码配对。",
                                );
                                dialog
                                    .title(title)
                                    .entrance(DialogEntrance::None)
                                    .centered()
                                    .on_ok(|_, _, _| false)
                                    .child(
                                        div()
                                            .text_size(pal_confirm.fonts.xs)
                                            .text_color(pal_confirm.text_secondary)
                                            .child(detail),
                                    )
                                    .footer(
                                        h_flex()
                                            .w_full()
                                            .justify_end()
                                            .gap_2()
                                            .child(
                                                action_button(
                                                    "remote-hub-kill-all-cancel",
                                                    tr(locale, "Cancel", "取消"),
                                                    ControlTone::Ghost,
                                                    ControlSize::Default,
                                                    &pal_confirm,
                                                )
                                                .on_click(|_, window, cx| window.close_dialog(cx)),
                                            )
                                            .child(
                                                action_button(
                                                    "remote-hub-kill-all-confirm",
                                                    tr(locale, "Remove All", "全部移除"),
                                                    ControlTone::Danger,
                                                    ControlSize::Default,
                                                    &pal_confirm,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    st_ok.update(
                                                        cx,
                                                        AppState::revoke_all_mobile_devices,
                                                    );
                                                    window.close_dialog(cx);
                                                }),
                                            ),
                                    )
                            });
                        }),
                    )
                }),
        )
        .when(devices.is_empty(), |col| {
            col.child(
                div()
                    .py_2()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(tr(
                        locale,
                        "No devices connected yet. Scan the QR code above or click Open in Browser.",
                        "还没有已连接的设备。扫描上方二维码或点击「在浏览器打开」即可开始。",
                    )),
            )
        })
        .when(!devices.is_empty(), |col| {
            col.children(devices.into_iter().enumerate().map(|(idx, dev)| {
                let dev_id_rev = dev.device_id.clone();
                let st_rev = app_state.clone();
                h_flex()
                    .w_full()
                    .min_w_0()
                    .py_2()
                    .gap_2p5()
                    .justify_between()
                    .items_center()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2p5()
                            .child(
                                Icon::new(LucideIcon::Smartphone)
                                    .size(palette.icon(15.0))
                                    .text_color(palette.text_secondary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(dev.name),
                            ),
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("set-dev-rev-{idx}").into()),
                            tr(locale, "Remove", "移除"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let id = dev_id_rev.clone();
                            st_rev.update(cx, |s, cx| s.revoke_mobile_device(&id, cx));
                        }),
                    )
            }))
        })
}

pub(super) fn render_advanced_card(
    app_state: &Entity<AppState>,
    relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let expanded = store.remote_hub_advanced_open;
    let is_live = store.desktop_remote_hub.is_some();
    let allowed_roots = store.config.remote_hub.allowed_browse_roots.clone();
    let has_custom_server = store
        .config
        .remote_hub
        .relay_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| !u.is_empty() && u != DEFAULT_PUBLIC_REMOTE_URL);
    let st_toggle = app_state.clone();
    let st_add_root = app_state.clone();

    v_flex()
        .w_full()
        .min_w_0()
        .pt_3()
        .gap_3()
        .map(|s| style_flat_section(s, palette))
        .child(
            h_flex()
                .id("remote-hub-adv-toggle")
                .w_full()
                .justify_between()
                .items_center()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    st_toggle.update(cx, |s, cx| {
                        s.store.remote_hub_advanced_open = !s.store.remote_hub_advanced_open;
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if expanded {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(palette.icon(14.0))
                            .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child(tr(locale, "Advanced Settings", "高级设置")),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(if has_custom_server {
                            tr(locale, "Custom server", "自定义服务器")
                        } else {
                            tr(locale, "Folders & server", "可访问文件夹与服务器")
                        }),
                ),
        )
        .when(expanded, |col| {
            col
                // Section A: Allowed workspace folders
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .pt_1()
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(tr(
                                                    locale,
                                                    "Allowed Folders",
                                                    "允许远程访问的文件夹",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    locale,
                                                    "Open projects are already accessible. Add extra parent folders if needed.",
                                                    "已打开的项目默认可访问，如需新建其他目录项目可在此添加。",
                                                )),
                                        ),
                                )
                                .child(
                                    action_button(
                                        "set-remote-hub-add-root",
                                        tr(locale, "Add Folder", "添加文件夹"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::FolderOpen))
                                    .on_click(move |_, _, cx| {
                                        let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some(
                                                tr(
                                                    locale,
                                                    "Select folder for remote access",
                                                    "选择允许远程访问的文件夹",
                                                )
                                                .into(),
                                            ),
                                        });
                                        let weak = st_add_root.downgrade();
                                        cx.spawn(async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await
                                                && let Some(dir) = paths.into_iter().next()
                                            {
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.add_remote_browse_root(&dir, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    }),
                                ),
                        )
                        .children(allowed_roots.into_iter().enumerate().map(|(idx, root)| {
                            let root_rm = root.clone();
                            let st_rm = app_state.clone();
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .py_1()
                                .gap_2()
                                .justify_between()
                                .items_center()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.xs)
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_primary)
                                        .child(root),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-remote-hub-rm-root-{idx}").into(),
                                        ),
                                        tr(locale, "Remove", "移除"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let r = root_rm.clone();
                                        st_rm.update(cx, |s, cx| {
                                            s.remove_remote_browse_root(&r, cx);
                                        });
                                    }),
                                )
                        })),
                )
                // Section B: Optional custom server address (pre-filled with default hosted URL)
                .when_some(relay_url_in, |inner, input_ent| {
                    let st_save = app_state.clone();
                    let st_reset = app_state.clone();
                    let input_for_save = input_ent.clone();
                    let input_for_reset = input_ent.clone();
                    inner.child(
                        v_flex()
                            .w_full()
                            .gap_2()
                            .pt_2p5()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(locale, "Server Address", "服务器地址")),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(200.0))
                                            .child(with_input_edit_context_menu(
                                                Input::new(input_ent).small(),
                                                input_ent,
                                                app_state,
                                            )),
                                    )
                                    .child(
                                        action_button(
                                            "set-remote-relay-connect",
                                            if is_live {
                                                tr(locale, "Save & reconnect", "保存并重连")
                                            } else {
                                                tr(locale, "Save", "保存")
                                            },
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let url = input_for_save.read(cx).value().to_string();
                                            st_save.update(cx, |s, cx| {
                                                s.connect_desktop_relay(url, cx);
                                            });
                                        }),
                                    )
                                    .when(has_custom_server, |row| {
                                        row.child(
                                            action_button(
                                                "set-remote-relay-reset",
                                                tr(locale, "Reset", "恢复默认"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                input_for_reset.update(cx, |st, cx| {
                                                    st.set_value(
                                                        DEFAULT_PUBLIC_REMOTE_URL.to_owned(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                st_reset.update(cx, |s, cx| {
                                                    s.connect_desktop_relay(String::new(), cx);
                                                });
                                            }),
                                        )
                                    }),
                            ),
                    )
                })
        })
}
