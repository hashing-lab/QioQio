//! Settings section for opt-in Mobile & Browser Remote Hub (PWA + QR pairing + Kill Switch).

use std::net::SocketAddr;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, IntoElement, ParentElement as _, Styled as _, div, px,
};
use qioqio_daemon::{DeviceRole, PairChallengeStatus};

use crate::domain::ToastLevel;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

/// Renders the Mobile & Browser Remote Hub card inside Settings → Network.
pub(super) fn render_remote_hub_settings_section(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let hub = store.desktop_remote_hub.clone();
    let is_live = hub.is_some();

    let st_toggle = app_state.clone();
    let st_pair = app_state.clone();
    let st_kill = app_state.clone();

    v_flex()
        .w_full()
        .min_w_0()
        .p_4()
        .gap_3()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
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
                                            "Off by default. Pair phones or browsers via 6-digit code to view and approve Desktop & CLI sessions.",
                                            "默认关闭。开启后可通过 6 位核对码配对手机或浏览器，实时查看与审批 Desktop 及 CLI 会话。",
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
                        let addr = SocketAddr::from(([127, 0, 0, 1], 8788));
                        st_toggle.update(cx, |s, cx| s.start_desktop_remote_hub(addr, cx));
                    })
                })),
        )
        .when_some(hub, |col, hub_handle| {
            let base_url = hub_handle.base_http_url();
            let copy_url = base_url.clone();
            let st_copy = app_state.clone();
            let pending = hub_handle.pending_pairings();
            let devices = hub_handle.paired_devices();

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
                                        .tooltip(tr(locale, "Copy URL", "复制地址"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_url.clone(),
                                            ));
                                            st_copy.update(cx, |s, cx| {
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(locale, "Copied Companion URL", "已复制伴侣中心地址"),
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
                                        "Connect via LAN / Tailscale Serve, or bridge remotely with `qioqio-harness remote relay` (E2EE).",
                                        "支持局域网 / Tailscale 直连，或配合 `qioqio-harness remote relay` 端到端加密公网穿透。",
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
                                    tr(locale, "New Pairing Code", "生成配对码"),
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
            .when(!pending.is_empty(), |box_col| {
                box_col.child(
                    v_flex()
                        .gap_1p5()
                        .children(pending.into_iter().enumerate().map(|(idx, ch)| {
                            let pid_op = ch.pair_id.clone();
                            let pid_vw = ch.pair_id.clone();
                            let pid_rej = ch.pair_id.clone();
                            let st_op = app_state.clone();
                            let st_vw = app_state.clone();
                            let st_rej = app_state.clone();
                            let awaiting_approval =
                                ch.status == PairChallengeStatus::PendingApproval;
                            let subtitle = if awaiting_approval {
                                format!(
                                    "{} · {} ({})",
                                    ch.pair_id,
                                    ch.device_name.as_deref().unwrap_or("Remote Device"),
                                    tr(locale, "waiting for your approval", "等待你批准")
                                )
                            } else {
                                format!("{base_url}/?pair={}", ch.pair_id)
                            };
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(palette.bg_canvas)
                                .border_1()
                                .border_color(palette.accent.opacity(0.24))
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
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                )
                                .when(awaiting_approval, |row| {
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("set-pair-ok-op-{idx}").into(),
                                                    ),
                                                    tr(locale, "Approve", "批准"),
                                                    ControlTone::Primary,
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
                                                        format!("set-pair-ok-vw-{idx}").into(),
                                                    ),
                                                    tr(locale, "Read-Only", "只读批准"),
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
                                })
                        })),
                )
            })
            .when(!devices.is_empty(), |box_col| {
                box_col.child(
                    v_flex()
                        .gap_1()
                        .children(devices.into_iter().enumerate().map(|(idx, dev)| {
                            let dev_id = dev.device_id.clone();
                            let st_rev = app_state.clone();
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
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_primary)
                                        .child(format!(
                                            "{} ({} · {})",
                                            dev.name,
                                            dev.role.as_str(),
                                            dev.device_id
                                        )),
                                )
                                .child(
                                    div().flex_shrink_0().child(
                                        action_button(
                                            ElementId::Name(format!("set-dev-rev-{idx}").into()),
                                            tr(locale, "Revoke", "吊销"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let id = dev_id.clone();
                                            st_rev.update(cx, |s, cx| s.revoke_mobile_device(&id, cx));
                                        }),
                                    ),
                                )
                        })),
                )
            })
        })
}
