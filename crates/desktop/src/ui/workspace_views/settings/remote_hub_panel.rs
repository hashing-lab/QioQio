//! Settings section for opt-in Mobile & Browser Remote Hub:
//! - Live Desktop thread bridge (view, prompt, HITL approval, Diff review, new threads)
//! - Outbound zero-knowledge E2EE Relay v2 (`wss://` / `ws://`) with status & reconnect telemetry
//! - Native GPUI QR code + 6-digit pairing confirmation + persistent RBAC device management + Kill Switch

use std::net::SocketAddr;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, IntoElement, ParentElement as _, Styled as _, div, px,
};
use qioqio_daemon::{DeviceRole, PairChallengeStatus, RelayConnectionStatus};

use crate::domain::ToastLevel;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::qr_code::{encode_qr_code, render_qr_code};

fn next_role(role: DeviceRole) -> DeviceRole {
    match role {
        DeviceRole::Viewer => DeviceRole::Operator,
        DeviceRole::Operator => DeviceRole::Admin,
        DeviceRole::Admin => DeviceRole::Viewer,
    }
}

/// Renders the Mobile & Browser Remote Hub card inside Settings → Network.
pub(super) fn render_remote_hub_settings_section(
    app_state: &Entity<AppState>,
    relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let hub = store.desktop_remote_hub.clone();
    let bind_port = store.config.remote_hub.bind_port;
    let saved_host_id = store.config.remote_hub.host_id.clone();
    let allowed_roots = store.config.remote_hub.allowed_browse_roots.clone();
    let is_live = hub.is_some();

    let st_toggle = app_state.clone();
    let st_add_root = app_state.clone();
    let st_pair = app_state.clone();
    let st_kill = app_state.clone();

    v_flex()
        .w_full()
        .min_w_0()
        .p_4()
        .gap_3()
        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size(px(36.0))
                                .flex_shrink_0()
                                .rounded_xl()
                                .bg(if is_live {
                                    palette.accent_soft
                                } else {
                                    palette.bg_sidebar
                                })
                                .border_1()
                                .border_color(if is_live {
                                    palette.accent.opacity(0.28)
                                } else {
                                    palette.border_subtle
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(LucideIcon::Smartphone)
                                        .size(palette.icon(17.0))
                                        .text_color(if is_live {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        }),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(tr(
                                                    locale,
                                                    "Mobile & Browser Companion Hub",
                                                    "移动端与浏览器伴侣中心",
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1()
                                                .px_2()
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(if is_live {
                                                    palette.success_soft
                                                } else {
                                                    palette.bg_sidebar
                                                })
                                                .child(
                                                    div()
                                                        .size(px(6.0))
                                                        .rounded_full()
                                                        .bg(if is_live {
                                                            palette.success
                                                        } else {
                                                            palette.text_muted
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(if is_live {
                                                            palette.success
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(if is_live {
                                                            tr(locale, "Running", "运行中")
                                                        } else {
                                                            tr(locale, "Off", "未开启")
                                                        }),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Off by default. Pair phones or browsers via QR code to stream Desktop threads, review diffs, and approve actions over LAN or zero-knowledge E2EE Relay.",
                                            "默认关闭。开启后可扫码配对手机或浏览器，通过局域网或零知识 E2EE 中继实时接力桌面端会话、审查 Diff 与审批操作。",
                                        )),
                                ),
                        ),
                )
                .child(div().flex_shrink_0().child(if is_live {
                    action_button(
                        "set-remote-hub-stop",
                        tr(locale, "Stop Hub", "关闭中心"),
                        ControlTone::Danger,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_toggle.update(cx, AppState::stop_desktop_remote_hub);
                    })
                } else {
                    action_button(
                        "set-remote-hub-start",
                        tr(locale, "Start Hub", "开启中心"),
                        ControlTone::Secondary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let addr = SocketAddr::from(([127, 0, 0, 1], bind_port));
                        st_toggle.update(cx, |s, cx| s.start_desktop_remote_hub(addr, cx));
                    })
                })),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded_lg()
                .bg(palette.bg_canvas)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Allowed Workspace Browse Roots",
                                            "允许远程浏览的工作区根目录",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Open local projects are always browsable. Add parent folders here so paired mobile/web clients can browse and open new projects safely.",
                                            "已打开的本地项目默认可浏览；在此添加额外父目录，即可在手机或浏览器端安全地逐级浏览并新建项目。",
                                        )),
                                ),
                        )
                        .child(
                            action_button(
                                "set-remote-hub-add-root",
                                tr(locale, "Add Folder", "添加目录"),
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
                                            "Select directory for remote workspace browsing",
                                            "选择允许远程浏览的根目录",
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
                .when(allowed_roots.is_empty(), |box_col| {
                    box_col.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No extra browse roots configured (only open local projects are browsable).",
                                "暂未配置额外浏览根目录（当前仅允许浏览已打开的本地项目）。",
                            )),
                    )
                })
                .when(!allowed_roots.is_empty(), |box_col| {
                    box_col.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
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
                }),
        )
        .when_some(hub, |col, hub_handle| {
            let base_url = hub_handle.base_http_url();
            let copy_url = base_url.clone();
            let st_copy = app_state.clone();
            let pending = hub_handle.pending_pairings();
            let devices = hub_handle.paired_devices();
            let relay_status = hub_handle.relay_status.clone();
            let relay_connected = matches!(
                relay_status,
                RelayConnectionStatus::Connected { .. }
                    | RelayConnectionStatus::Connecting
                    | RelayConnectionStatus::Reconnecting { .. }
            );
            let (relay_badge_text, relay_badge_color, relay_badge_bg) = match &relay_status {
                RelayConnectionStatus::Connected { online_peers, .. } => (
                    match locale {
                        crate::i18n::Locale::ZhCn => {
                            format!("E2EE 中继在线 · {online_peers} 台设备")
                        }
                        crate::i18n::Locale::EnUs => {
                            format!("E2EE Relay Online · {online_peers} peer(s)")
                        }
                    },
                    palette.success,
                    palette.success_soft,
                ),
                RelayConnectionStatus::Connecting => (
                    tr(locale, "Connecting E2EE Relay…", "正在连接 E2EE 中继…").to_owned(),
                    palette.accent,
                    palette.accent_soft,
                ),
                RelayConnectionStatus::Reconnecting { attempt, .. } => (
                    match locale {
                        crate::i18n::Locale::ZhCn => format!("中继重连中 (#{attempt})"),
                        crate::i18n::Locale::EnUs => format!("Relay Reconnecting (#{attempt})"),
                    },
                    palette.warning,
                    palette.warning_soft,
                ),
                RelayConnectionStatus::Error { message } => (
                    format!(
                        "{}: {}",
                        tr(locale, "Relay Error", "中继异常"),
                        message.chars().take(48).collect::<String>()
                    ),
                    palette.danger,
                    palette.danger_soft,
                ),
                RelayConnectionStatus::Disconnected => (
                    tr(locale, "Local / LAN Only", "仅本地 / 局域网").to_owned(),
                    palette.text_muted,
                    palette.bg_sidebar,
                ),
            };

            col.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(palette.bg_canvas)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(palette.fonts.xs)
                                            .font_family(palette.mono_font_family)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(base_url.clone()),
                                    )
                                    .child(
                                        icon_button(
                                            "set-remote-hub-copy-url",
                                            LucideIcon::Copy,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(tr(locale, "Copy Local URL", "复制本地地址"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_url.clone(),
                                            ));
                                            st_copy.update(cx, |s, cx| {
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(
                                                        locale,
                                                        "Copied Companion URL",
                                                        "已复制伴侣中心地址",
                                                    ),
                                                    Some(copy_url.clone()),
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Local endpoint is loopback-only. Attach an HTTPS/WSS E2EE Relay below for zero-config public mobile access.",
                                        "本地监听仅限回环安全访问；配置下方 HTTPS/WSS 零知识中继即可实现公网手机扫码直连。",
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .child(
                                action_button(
                                    "set-remote-hub-new-pair",
                                    tr(locale, "New QR / Code", "生成配对码"),
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_pair.update(cx, AppState::start_mobile_pairing);
                                }),
                            )
                            .child(
                                action_button(
                                    "set-remote-hub-kill-all",
                                    tr(locale, "Revoke All", "全部吊销"),
                                    ControlTone::Danger,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_kill.update(cx, AppState::revoke_all_mobile_devices);
                                }),
                            ),
                    ),
            )
            // Zero-Knowledge E2EE Relay v2 bar
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(palette.bg_canvas)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(tr(
                                                locale,
                                                "Zero-Knowledge E2EE Relay",
                                                "零知识 E2EE 公网中继",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(relay_badge_bg)
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(relay_badge_color)
                                            .child(relay_badge_text),
                                    ),
                            )
                            .when_some(saved_host_id.clone(), |row, hid| {
                                row.child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted)
                                        .child(hid),
                                )
                            }),
                    )
                    .when_some(relay_url_in, |box_col, input_ent| {
                        let st_conn = app_state.clone();
                        let st_disc = app_state.clone();
                        let input_for_click = input_ent.clone();
                        box_col.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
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
                                        if relay_connected {
                                            tr(locale, "Reconnect", "重连中继")
                                        } else {
                                            tr(locale, "Connect Relay", "连接中继")
                                        },
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let url = input_for_click.read(cx).value().to_string();
                                        st_conn.update(cx, |s, cx| {
                                            s.connect_desktop_relay(url, cx);
                                        });
                                    }),
                                )
                                .when(relay_connected, |row| {
                                    row.child(
                                        action_button(
                                            "set-remote-relay-disconnect",
                                            tr(locale, "Disconnect", "断开"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_disc.update(cx, AppState::disconnect_desktop_relay);
                                        }),
                                    )
                                }),
                        )
                    }),
            )
            // Active Pairing Challenges + Native GPUI QR Code
            .when(!pending.is_empty(), |box_col| {
                box_col.child(
                    v_flex()
                        .gap_2()
                        .children(pending.into_iter().enumerate().map(|(idx, ch)| {
                            let pid_adm = ch.pair_id.clone();
                            let pid_op = ch.pair_id.clone();
                            let pid_vw = ch.pair_id.clone();
                            let pid_rej = ch.pair_id.clone();
                            let st_adm = app_state.clone();
                            let st_op = app_state.clone();
                            let st_vw = app_state.clone();
                            let st_rej = app_state.clone();
                            let st_copy_pair = app_state.clone();
                            let pair_url = hub_handle.pairing_url_for(&ch.pair_id);
                            let pair_url_copy = pair_url.clone();
                            let qr_matrix = encode_qr_code(&pair_url);
                            let is_relay_qr = pair_url.contains("#v=2&");
                            let awaiting_approval =
                                ch.status == PairChallengeStatus::PendingApproval;
                            let subtitle = if awaiting_approval {
                                format!(
                                    "{} · {} ({})",
                                    ch.pair_id,
                                    ch.device_name.as_deref().unwrap_or("Remote Device"),
                                    tr(locale, "waiting for your approval", "等待你批准")
                                )
                            } else if is_relay_qr {
                                tr(
                                    locale,
                                    "Scan QR on your phone (E2EE bootstrap secret stays in #fragment and never reaches the Relay).",
                                    "手机扫码即连（E2EE 配对密钥仅存在于 URL #fragment 中，绝不发往中继服务器）。",
                                )
                                .to_owned()
                            } else {
                                pair_url.clone()
                            };

                            h_flex()
                                .w_full()
                                .min_w_0()
                                .p_3()
                                .rounded_lg()
                                .bg(palette.bg_canvas)
                                .border_1()
                                .border_color(palette.accent.opacity(0.28))
                                .items_center()
                                .gap_3()
                                .when_some(qr_matrix, |row, qr| {
                                    row.child(render_qr_code(&qr, 140.0, palette))
                                })
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1p5()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.sm)
                                                        .font_family(palette.mono_font_family)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.accent)
                                                        .child(format!(
                                                            "{}: {}",
                                                            tr(locale, "6-Digit Code", "6 位核对码"),
                                                            ch.confirm_code
                                                        )),
                                                )
                                                .child(
                                                    icon_button(
                                                        ElementId::Name(
                                                            format!("set-pair-copy-{idx}").into(),
                                                        ),
                                                        LucideIcon::Copy,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .tooltip(tr(
                                                        locale,
                                                        "Copy Pairing Link",
                                                        "复制配对链接",
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                pair_url_copy.clone(),
                                                            ),
                                                        );
                                                        st_copy_pair.update(cx, |s, cx| {
                                                            s.store.push_toast(
                                                                ToastLevel::Info,
                                                                tr(
                                                                    locale,
                                                                    "Copied Pairing Link",
                                                                    "已复制配对链接",
                                                                ),
                                                                None,
                                                            );
                                                            cx.notify();
                                                        });
                                                    }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(subtitle),
                                        )
                                        .when(awaiting_approval, |inner| {
                                            inner.child(
                                                h_flex()
                                                    .flex_wrap()
                                                    .gap_1p5()
                                                    .pt_1()
                                                    .child(
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("set-pair-ok-adm-{idx}")
                                                                    .into(),
                                                            ),
                                                            tr(
                                                                locale,
                                                                "Approve (Admin)",
                                                                "完全批准 (Admin)",
                                                            ),
                                                            ControlTone::Primary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let id = pid_adm.clone();
                                                            st_adm.update(cx, |s, cx| {
                                                                s.approve_mobile_pairing(
                                                                    &id,
                                                                    DeviceRole::Admin,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("set-pair-ok-op-{idx}")
                                                                    .into(),
                                                            ),
                                                            tr(
                                                                locale,
                                                                "Operator",
                                                                "操作员 (Operator)",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let id = pid_op.clone();
                                                            st_op.update(cx, |s, cx| {
                                                                s.approve_mobile_pairing(
                                                                    &id,
                                                                    DeviceRole::Operator,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("set-pair-ok-vw-{idx}")
                                                                    .into(),
                                                            ),
                                                            tr(locale, "Read-Only", "只读 (Viewer)"),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let id = pid_vw.clone();
                                                            st_vw.update(cx, |s, cx| {
                                                                s.approve_mobile_pairing(
                                                                    &id,
                                                                    DeviceRole::Viewer,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("set-pair-rej-{idx}").into(),
                                                            ),
                                                            tr(locale, "Reject", "拒绝"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let id = pid_rej.clone();
                                                            st_rej.update(cx, |s, cx| {
                                                                s.reject_mobile_pairing(&id, cx);
                                                            });
                                                        }),
                                                    ),
                                            )
                                        }),
                                )
                        })),
                )
            })
            // Persisted Paired Devices with live role toggle + individual Revoke
            .when(!devices.is_empty(), |box_col| {
                box_col.child(
                    v_flex()
                        .gap_1()
                        .children(devices.into_iter().enumerate().map(|(idx, dev)| {
                            let dev_id_rev = dev.device_id.clone();
                            let dev_id_role = dev.device_id.clone();
                            let next_r = next_role(dev.role);
                            let st_rev = app_state.clone();
                            let st_role = app_state.clone();
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .py_2()
                                .gap_2()
                                .justify_between()
                                .items_center()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(dev.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.micro)
                                                .font_family(palette.mono_font_family)
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{} · {}",
                                                    dev.role.as_str(),
                                                    dev.device_id
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_1()
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-dev-role-{idx}").into(),
                                                ),
                                                format!("→ {}", next_r.as_str()),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let id = dev_id_role.clone();
                                                st_role.update(cx, |s, cx| {
                                                    s.set_mobile_device_role(&id, next_r, cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(format!("set-dev-rev-{idx}").into()),
                                                tr(locale, "Revoke", "吊销"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let id = dev_id_rev.clone();
                                                st_rev.update(cx, |s, cx| {
                                                    s.revoke_mobile_device(&id, cx);
                                                });
                                            }),
                                        ),
                                )
                        })),
                )
            })
        })
}
