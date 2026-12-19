//! Simplified, unified public-cloud Remote Access view for QioQio Desktop (pure GPUI):
//! - Single Start/Stop toggle that connects automatically to the hosted public service
//! - Clean Hero QR Stage (scan on phone, open in browser, or copy link)
//! - Smooth Pending-Approval confirmation card (Admin by default, zero role-switcher clutter)
//! - Connected Devices list + collapsed Advanced Settings (folders & custom server URL).

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_daemon::{DeviceRole, PairChallengeStatus, PairChallengeView, RelayConnectionStatus};

use crate::domain::ToastLevel;
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::state::remote_workspace::DesktopRemoteHubHandle;
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, style_surface_card,
};
use crate::ui::motion;
use crate::ui::qr_code::{encode_qr_code, render_qr_code};

use super::remote_hub_sections::{render_advanced_card, render_devices_card};

pub(crate) fn format_six_digit_code(code: &str) -> String {
    let digits: String = code.chars().filter(char::is_ascii_digit).collect();
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        code.to_owned()
    }
}

fn format_remaining_mmss(expires_at_ms: u64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = expires_at_ms.saturating_sub(now_ms) / 1000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn remote_status_meta(
    hub: Option<&DesktopRemoteHubHandle>,
    locale: Locale,
    palette: &DesktopPalette,
) -> (String, gpui_kit::Hsla, gpui_kit::Hsla) {
    match hub {
        None => (
            tr(locale, "Off", "未开启").to_owned(),
            palette.text_muted,
            palette.bg_sidebar,
        ),
        Some(h) => match &h.relay_status {
            RelayConnectionStatus::Connected { online_peers, .. } if *online_peers > 0 => (
                match locale {
                    Locale::ZhCn => format!("在线 · {online_peers} 台设备"),
                    Locale::EnUs => format!("Online · {online_peers} device(s)"),
                },
                palette.success,
                palette.success_soft,
            ),
            RelayConnectionStatus::Connected { .. } => (
                tr(locale, "Ready", "已就绪").to_owned(),
                palette.success,
                palette.success_soft,
            ),
            RelayConnectionStatus::Error { .. } => (
                tr(locale, "Connection Error", "连接异常").to_owned(),
                palette.danger,
                palette.danger_soft,
            ),
            RelayConnectionStatus::Reconnecting { .. } => (
                tr(locale, "Reconnecting…", "正在重连…").to_owned(),
                palette.warning,
                palette.warning_soft,
            ),
            RelayConnectionStatus::Connecting | RelayConnectionStatus::Disconnected => (
                tr(locale, "Connecting…", "连接中…").to_owned(),
                palette.accent,
                palette.accent_soft,
            ),
        },
    }
}

/// Renders the floating Remote Access modal dialog over the current workspace.
pub fn render_remote_access_modal(
    app_state: &Entity<AppState>,
    relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let hub = store.desktop_remote_hub.clone();
    let is_live = hub.is_some();
    let pal = *palette;
    let (status_summary, status_fg, status_bg) = remote_status_meta(hub.as_ref(), locale, palette);

    let st_backdrop = app_state.clone();
    let st_close_x = app_state.clone();
    let st_toggle = app_state.clone();

    div()
        .id("remote-access-modal-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.modal_scrim())
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.remote_access_modal_open = false;
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("remote-access-modal-dialog")
                .w(px(600.0))
                .max_w(px(640.0))
                .max_h(px(660.0))
                .rounded_2xl()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border)
                .shadow_lg()
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                // Header
                .child(
                    h_flex()
                        .px_5()
                        .py_3p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(pal.border_subtle)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(LucideIcon::Smartphone)
                                        .size(pal.icon(16.0))
                                        .text_color(if is_live {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(tr(locale, "Remote Access", "远程访问")),
                                )
                                .when(is_live, |row| {
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_1()
                                            .px_2()
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(status_bg)
                                            .child(
                                                div()
                                                    .size(px(6.0))
                                                    .rounded_full()
                                                    .bg(status_fg),
                                            )
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(status_fg)
                                                    .child(status_summary),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .when(is_live, |row| {
                                    let st_stop = st_toggle.clone();
                                    row.child(
                                        action_button(
                                            "remote-modal-stop",
                                            tr(locale, "Turn Off", "关闭远程"),
                                            ControlTone::Danger,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_stop.update(cx, AppState::stop_desktop_remote_hub);
                                        }),
                                    )
                                })
                                .child(
                                    icon_button(
                                        "remote-modal-close",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(tr(locale, "Close", "关闭"))
                                    .on_click(move |_, _, cx| {
                                        st_close_x.update(cx, |s, cx| {
                                            s.store.remote_access_modal_open = false;
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Scrollable Body
                .child(
                    v_flex()
                        .id("remote-access-modal-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .p_5()
                        .gap_4()
                        .when(!is_live, |body| {
                            let st_start = st_toggle.clone();
                            body.child(
                                v_flex()
                                    .w_full()
                                    .py_6()
                                    .px_4()
                                    .items_center()
                                    .gap_3()
                                    .map(|s| style_surface_card(s, palette))
                                    .child(
                                        div()
                                            .size(px(48.0))
                                            .rounded_2xl()
                                            .bg(pal.accent_soft)
                                            .border_1()
                                            .border_color(pal.accent.opacity(0.28))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(LucideIcon::Smartphone)
                                                    .size(pal.icon(22.0))
                                                    .text_color(pal.accent),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(pal.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_primary)
                                            .child(tr(
                                                locale,
                                                "Continue from your phone or browser",
                                                "用手机或浏览器随时继续你的工作",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(400.0))
                                            .text_center()
                                            .text_size(pal.fonts.xs)
                                            .text_color(pal.text_muted)
                                            .child(tr(
                                                locale,
                                                "Privately encrypted from end to end, automatically choosing the fastest route wherever you are.",
                                                "全程加密传输，无论在家还是外出，都会自动为你选择最快的连接线路。",
                                            )),
                                    )
                                    .child(
                                        div().pt_1().child(
                                            action_button(
                                                "remote-modal-start",
                                                tr(locale, "Enable Remote Access", "开启远程访问"),
                                                ControlTone::Primary,
                                                ControlSize::Default,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_start.update(cx, |s, cx| {
                                                    let addr = s.configured_remote_hub_bind_addr();
                                                    s.start_desktop_remote_hub(addr, cx);
                                                });
                                            }),
                                        ),
                                    ),
                            )
                        })
                        .when_some(hub.as_ref(), |body, hub_handle| {
                            body.child(render_pairing_hero_card(
                                app_state,
                                hub_handle,
                                locale,
                                palette,
                            ))
                            .child(render_devices_card(
                                app_state,
                                hub_handle.paired_devices(),
                                locale,
                                palette,
                            ))
                        })
                        .child(render_advanced_card(app_state, relay_url_in, palette, cx)),
                ),
            "anim-modal-remote-access",
        ))
}

/// Renders the unified Remote Access section (used in Settings).
pub(super) fn render_remote_hub_settings_section(
    app_state: &Entity<AppState>,
    relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let hub = store.desktop_remote_hub.clone();
    let is_live = hub.is_some();

    let st_toggle = app_state.clone();
    let (status_summary, status_fg, status_bg) = remote_status_meta(hub.as_ref(), locale, palette);

    v_flex()
        .w_full()
        .min_w_0()
        .gap_4()
        // 1. Compact Master Status Card
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .p_4()
                .justify_between()
                .items_center()
                .gap_3()
                .map(|s| style_surface_card(s, palette))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size(px(38.0))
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
                                        .size(palette.icon(18.0))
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
                                                    "Remote Access",
                                                    "远程访问",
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
                                                .bg(status_bg)
                                                .child(
                                                    div()
                                                        .size(px(6.0))
                                                        .rounded_full()
                                                        .bg(status_fg),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(status_fg)
                                                        .child(status_summary),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Continue on your phone or browser from anywhere. Privately encrypted with automatic best-route connection.",
                                            "用手机或浏览器随时继续你的工作，全程加密，自动选择最快线路。",
                                        )),
                                ),
                        ),
                )
                .child(div().flex_shrink_0().child(if is_live {
                    action_button(
                        "set-remote-hub-stop",
                        tr(locale, "Turn Off", "关闭远程"),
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
                        tr(locale, "Enable Remote Access", "开启远程访问"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_toggle.update(cx, |s, cx| {
                            let addr = s.configured_remote_hub_bind_addr();
                            s.start_desktop_remote_hub(addr, cx);
                        });
                    })
                })),
        )
        // 2. Hero Pairing / Instant Approval Card (only when live)
        .when_some(hub.as_ref(), |col, hub_handle| {
            col.child(render_pairing_hero_card(
                app_state,
                hub_handle,
                locale,
                palette,
            ))
        })
        // 3. Connected Devices (Admin by default, clean list)
        .when_some(hub.as_ref(), |col, hub_handle| {
            col.child(render_devices_card(
                app_state,
                hub_handle.paired_devices(),
                locale,
                palette,
            ))
        })
        // 4. Collapsed Advanced Settings (folders + optional custom server address)
        .child(render_advanced_card(app_state, relay_url_in, palette, cx))
}

fn render_pairing_hero_card(
    app_state: &Entity<AppState>,
    hub: &DesktopRemoteHubHandle,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let pending = hub.pending_pairings();
    if let Some(ch) = pending
        .iter()
        .find(|c| c.status == PairChallengeStatus::PendingApproval)
        .cloned()
    {
        return render_approval_hero(app_state, ch, locale, palette).into_any_element();
    }

    // Wait briefly until public connection is ready (or surface a clean retry card on error).
    match &hub.relay_status {
        RelayConnectionStatus::Error { .. } => {
            let st_retry = app_state.clone();
            return h_flex()
                .w_full()
                .p_5()
                .justify_between()
                .items_center()
                .gap_3()
                .map(|s| style_surface_card(s, palette))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Could not reach remote service",
                                    "暂时无法连接远程服务",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Check your internet connection and try again.",
                                    "请检查网络连接后点击重试。",
                                )),
                        ),
                )
                .child(
                    action_button(
                        "remote-retry-connect",
                        tr(locale, "Retry", "重试"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::RefreshCw))
                    .on_click(move |_, _, cx| {
                        st_retry.update(cx, |s, cx| {
                            let url = s.store.config.remote_hub.effective_relay_url();
                            s.connect_desktop_relay(url, cx);
                        });
                    }),
                )
                .into_any_element();
        }
        RelayConnectionStatus::Connecting
        | RelayConnectionStatus::Reconnecting { .. }
        | RelayConnectionStatus::Disconnected => {
            return h_flex()
                .w_full()
                .p_5()
                .items_center()
                .gap_3()
                .map(|s| style_surface_card(s, palette))
                .child(
                    Icon::new(LucideIcon::RefreshCw)
                        .size(palette.icon(18.0))
                        .text_color(palette.accent),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Preparing remote connection…",
                                    "正在准备远程连接…",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Your QR code will appear automatically in a moment.",
                                    "连接就绪后将自动显示二维码。",
                                )),
                        ),
                )
                .into_any_element();
        }
        RelayConnectionStatus::Connected { .. } => {}
    }

    let active_qr: Option<PairChallengeView> = pending
        .into_iter()
        .find(|c| c.status == PairChallengeStatus::WaitingForClaim);
    let st_refresh = app_state.clone();
    let st_copy = app_state.clone();

    let Some(ch) = active_qr else {
        return h_flex()
            .w_full()
            .p_5()
            .justify_between()
            .items_center()
            .gap_3()
            .map(|s| style_surface_card(s, palette))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "QR code expired", "二维码已过期")),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "Generate a fresh QR code to connect a phone or browser.",
                                "点击重新生成有效二维码以连接手机或浏览器。",
                            )),
                    ),
            )
            .child(
                action_button(
                    "set-remote-hub-new-pair",
                    tr(locale, "Refresh QR", "刷新二维码"),
                    ControlTone::Primary,
                    ControlSize::Default,
                    palette,
                )
                .icon(Icon::new(LucideIcon::RefreshCw))
                .on_click(move |_, _, cx| {
                    st_refresh.update(cx, AppState::start_mobile_pairing);
                }),
            )
            .into_any_element();
    };

    let pair_url = hub.pairing_url_for(&ch.pair_id);
    let url_open = pair_url.clone();
    let url_copy = pair_url.clone();
    let qr_matrix = encode_qr_code(&pair_url);
    let countdown = format_remaining_mmss(ch.expires_at_ms);

    h_flex()
        .w_full()
        .min_w_0()
        .p_5()
        .gap_6()
        .items_center()
        .map(|s| style_surface_card(s, palette))
        .child(
            v_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .when_some(qr_matrix, |box_col, qr| {
                    box_col.child(render_qr_code(&qr, 168.0, palette))
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(
                            Icon::new(LucideIcon::Lock)
                                .size(palette.icon(12.0))
                                .text_color(palette.accent),
                        )
                        .child(tr(locale, "Encrypted · Auto fastest route", "全程加密 · 自动优选线路")),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_3p5()
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Connect a phone or browser",
                                    "扫码或在浏览器中打开",
                                )),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Icon::new(LucideIcon::Clock)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted)
                                        .child(countdown),
                                )
                                .child(
                                    icon_button(
                                        "set-remote-hub-new-pair",
                                        LucideIcon::RefreshCw,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(tr(locale, "Refresh QR Code", "刷新二维码"))
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, AppState::start_mobile_pairing);
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(tr(
                            locale,
                            "Scan with your phone camera, or open directly in a browser. Works anywhere — automatically uses direct connection when possible.",
                            "用手机相机或微信扫一扫左侧二维码，也可直接在浏览器中打开；无论在家还是外出，都会自动为你选择最快线路。",
                        )),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action_button(
                                "remote-open-in-browser",
                                tr(locale, "Open in Browser", "在浏览器打开"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::ArrowRight))
                            .on_click(move |_, _, cx| {
                                cx.open_url(&url_open);
                            }),
                        )
                        .child(
                            action_button(
                                "remote-copy-pair-link",
                                tr(locale, "Copy Link", "复制连接链接"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                                st_copy.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "Link Copied", "已复制连接链接"),
                                        Some(
                                            tr(
                                                locale,
                                                "Open or paste it on your phone or browser to connect",
                                                "在手机或电脑浏览器中打开或粘贴即可连接",
                                            )
                                            .to_owned(),
                                        ),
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
                            "After opening, confirm the 6-digit number matches and click Allow.",
                            "对方打开后，核对 6 位确认数字一致并点击「允许连接」即可。",
                        )),
                ),
        )
        .into_any_element()
}

fn render_approval_hero(
    app_state: &Entity<AppState>,
    ch: PairChallengeView,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let pid_ok = ch.pair_id.clone();
    let pid_rej = ch.pair_id.clone();
    let st_ok = app_state.clone();
    let st_rej = app_state.clone();
    let device_name = ch
        .device_name
        .unwrap_or_else(|| tr(locale, "New Device", "新设备").to_owned());

    h_flex()
        .w_full()
        .min_w_0()
        .p_5()
        .gap_5()
        .items_center()
        .justify_between()
        .rounded_xl()
        .bg(palette.accent_soft)
        .border_1()
        .border_color(palette.accent.opacity(0.45))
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
                            Icon::new(LucideIcon::Shield)
                                .size(palette.icon(16.0))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!("「{device_name}」请求连接"),
                                    Locale::EnUs => format!("“{device_name}” wants to connect"),
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(tr(
                            locale,
                            "Confirm this 6-digit number matches the other screen, then allow:",
                            "确认对方屏幕上的 6 位数字与下方一致后，点击允许连接：",
                        )),
                )
                .child(
                    div()
                        .pt_1()
                        .text_size(palette.fonts.hero)
                        .font_family(palette.mono_font_family)
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .text_color(palette.accent)
                        .child(format_six_digit_code(&ch.confirm_code)),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .child(
                    action_button(
                        "remote-hero-approve",
                        tr(locale, "Allow", "允许连接"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Check))
                    .on_click(move |_, _, cx| {
                        let id = pid_ok.clone();
                        st_ok.update(cx, |s, cx| {
                            s.approve_mobile_pairing(&id, DeviceRole::Admin, cx);
                        });
                    }),
                )
                .child(
                    action_button(
                        "remote-hero-reject",
                        tr(locale, "Reject", "拒绝"),
                        ControlTone::Ghost,
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::X))
                    .on_click(move |_, _, cx| {
                        let id = pid_rej.clone();
                        st_rej.update(cx, |s, cx| s.reject_mobile_pairing(&id, cx));
                    }),
                ),
        )
}
