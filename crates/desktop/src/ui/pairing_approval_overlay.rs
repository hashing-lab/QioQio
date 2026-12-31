//! Global floating pairing approval card shown at top-right of DesktopShell whenever a remote
//! device claims a pairing code while the user is working in Workspace / Schedules / Settings.
//! Grants `DeviceRole::Admin` directly with a single click (role switcher intentionally hidden).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    Styled as _, div, px,
};
use qioqio_daemon::{DeviceRole, PairChallengeStatus};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, PrimaryMode};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, style_floating_bubble};

fn format_code(code: &str) -> String {
    let digits: String = code.chars().filter(char::is_ascii_digit).collect();
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        code.to_owned()
    }
}

pub fn render_pairing_approval_overlay(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    if store.remote_access_modal_open || store.primary_mode == PrimaryMode::RemoteAccess {
        // Remote Access modal/page already shows the prominent inline approval hero card.
        return None;
    }
    let hub = store.desktop_remote_hub.as_ref()?;
    let pending = hub
        .pending_pairings()
        .into_iter()
        .find(|c| c.status == PairChallengeStatus::PendingApproval)?;

    let locale = store.active_locale();
    let device_name = pending
        .device_name
        .unwrap_or_else(|| tr(locale, "Remote device", "远程设备").to_owned());
    let pid_ok = pending.pair_id.clone();
    let pid_rej = pending.pair_id.clone();
    let st_ok = app_state.clone();
    let st_rej = app_state.clone();

    Some(
        style_floating_bubble(
            div()
                .id("global-pairing-approval-overlay")
                .absolute()
                .top(px(58.0))
                .right(px(20.0))
                .w(px(336.0))
                .p_4()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            palette,
        )
        .border_color(palette.accent.opacity(0.5))
        .child(
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .size(px(32.0))
                                    .flex_shrink_0()
                                    .rounded_lg()
                                    .bg(palette.accent_soft)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(LucideIcon::Smartphone)
                                            .size(palette.icon(16.0))
                                            .text_color(palette.accent),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(match locale {
                                                Locale::ZhCn => {
                                                    format!("「{device_name}」请求连接")
                                                }
                                                Locale::EnUs => {
                                                    format!("“{device_name}” wants to connect")
                                                }
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Confirm the 6-digit number matches, then allow",
                                                "确认对方屏幕上的 6 位数字一致后允许",
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .py_2()
                            .rounded_lg()
                            .bg(palette.bg_canvas)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(palette.fonts.lg)
                            .font_family(palette.mono_font_family)
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(palette.accent)
                            .child(format_code(&pending.confirm_code)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    action_button(
                                        "global-pair-approve",
                                        tr(locale, "Allow", "允许连接"),
                                        ControlTone::Primary,
                                        ControlSize::Default,
                                        palette,
                                    )
                                    .w_full()
                                    .icon(Icon::new(LucideIcon::Check))
                                    .on_click(move |_, _, cx| {
                                        let id = pid_ok.clone();
                                        st_ok.update(cx, |s, cx| {
                                            s.approve_mobile_pairing(&id, DeviceRole::Admin, cx);
                                        });
                                    }),
                                ),
                            )
                            .child(
                                action_button(
                                    "global-pair-reject",
                                    tr(locale, "Reject", "拒绝"),
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let id = pid_rej.clone();
                                    st_rej.update(cx, |s, cx| s.reject_mobile_pairing(&id, cx));
                                }),
                            ),
                    ),
            )
            .into_any_element(),
    )
}
