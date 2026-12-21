//! Theme-aware deterministic accent slots and attribution pills for multi-agent Room members.
//!
//! All colors adapt across `Light`, `Night`, `QioQio Cream`, and `QioQio Midnight` so participant
//! tags and status dots remain crisp and legible on every theme family.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px, rgb,
};

use crate::domain::{ParticipantTag, ROOM_ACCENT_SLOT_COUNT, RoomMemberState};
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::controls::inline_label;

/// Resolved foreground, soft fill, and subtle border colors for one Room participant accent slot.
#[derive(Clone, Copy, Debug)]
pub struct RoomAccentColors {
    pub fg: Hsla,
    pub bg: Hsla,
    pub border: Hsla,
}

/// Computes a contrast-safe accent triple for `slot` (`0..ROOM_ACCENT_SLOT_COUNT`) from `palette`.
#[must_use]
pub fn room_accent_colors(slot: u8, palette: &DesktopPalette) -> RoomAccentColors {
    let fg: Hsla = match slot % ROOM_ACCENT_SLOT_COUNT {
        0 => palette.status_running,
        1 => palette.success,
        2 => palette.purple,
        3 => palette.warning,
        4 => palette.danger,
        _ => {
            if palette.is_dark {
                rgb(0x5EEAD4).into()
            } else {
                rgb(0x0F766E).into()
            }
        }
    };
    let bg = fg.opacity(if palette.is_dark { 0.16 } else { 0.11 });
    let border = fg.opacity(if palette.is_dark { 0.36 } else { 0.26 });
    RoomAccentColors { fg, bg, border }
}

/// Maps a live [`RoomMemberState`] to a theme-aware status dot color.
#[must_use]
pub fn member_state_dot_color(state: RoomMemberState, palette: &DesktopPalette) -> Hsla {
    match state {
        RoomMemberState::Idle => palette.text_muted.opacity(0.65),
        RoomMemberState::Thinking => palette.purple,
        RoomMemberState::Streaming | RoomMemberState::RunningTools => palette.status_running,
        RoomMemberState::PendingApproval | RoomMemberState::WaitingUserInput => {
            palette.session_waiting_accent()
        }
        RoomMemberState::Error => palette.danger,
    }
}

/// Full bilingual status label for a [`RoomMemberState`].
#[must_use]
pub const fn member_state_label(state: RoomMemberState, locale: Locale) -> &'static str {
    match state {
        RoomMemberState::Idle => tr(locale, "Idle", "空闲"),
        RoomMemberState::Thinking => tr(locale, "Thinking", "思考中"),
        RoomMemberState::Streaming => tr(locale, "Streaming", "回复中"),
        RoomMemberState::RunningTools => tr(locale, "Running tools", "执行工具中"),
        RoomMemberState::PendingApproval => tr(locale, "Needs approval", "待审批"),
        RoomMemberState::WaitingUserInput => tr(locale, "Waiting for input", "等待输入"),
        RoomMemberState::Error => tr(locale, "Error", "异常"),
    }
}

/// Compact short status hint shown inside the 36px Member Strip when a member is busy or waiting.
#[must_use]
pub const fn member_state_short_label(state: RoomMemberState, locale: Locale) -> Option<&'static str> {
    match state {
        RoomMemberState::Idle => None,
        RoomMemberState::Thinking => Some(tr(locale, "thinking", "思考中")),
        RoomMemberState::Streaming => Some(tr(locale, "writing", "回复中")),
        RoomMemberState::RunningTools => Some(tr(locale, "tool", "工具中")),
        RoomMemberState::PendingApproval => Some(tr(locale, "approval", "待审批")),
        RoomMemberState::WaitingUserInput => Some(tr(locale, "input", "待回复")),
        RoomMemberState::Error => Some(tr(locale, "error", "异常")),
    }
}

/// Renders a crisp theme-aware `@handle` (+ optional display name) attribution pill.
pub fn render_participant_badge<T: Into<ElementId>>(
    tag: &ParticipantTag,
    id: T,
    show_display_name: bool,
    palette: &DesktopPalette,
) -> impl IntoElement + use<T> {
    let colors = room_accent_colors(tag.accent_slot, palette);
    let handle_text = format!("@{}", tag.handle);
    let extra_name = show_display_name
        .then(|| tag.display_name.trim())
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case(&tag.handle))
        .map(str::to_owned);

    h_flex()
        .id(id)
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .px_1p5()
        .py(px(1.5))
        .rounded(palette.controls.radius_sm)
        .bg(colors.bg)
        .border_1()
        .border_color(colors.border)
        .child(
            inline_label(handle_text, palette.fonts.micro, palette)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.fg),
        )
        .when_some(extra_name, |row, name| {
            row.child(
                div()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .max_w(px(120.0))
                    .truncate()
                    .child(name),
            )
        })
        .test_support()
}
