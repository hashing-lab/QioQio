use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, px, rgb, rgba};

use crate::domain::{SessionStatus, ThemePreference};
use crate::infra::syntax::TokenScope;
use crate::infra::terminal::TerminalColor;

#[derive(Clone, Copy, Debug)]
pub struct T3Palette {
    pub is_dark: bool,
    pub bg_canvas: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_titlebar: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_elevated: Hsla,
    pub bg_message_user: Hsla,
    pub bg_row_hover: Hsla,
    pub bg_row_active: Hsla,
    pub bg_code: Hsla,
    pub bg_terminal: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub border_focus: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub success: Hsla,
    pub success_soft: Hsla,
    pub warning: Hsla,
    pub warning_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub purple: Hsla,
    pub purple_soft: Hsla,
    pub diff_add_bg: Hsla,
    pub diff_add_fg: Hsla,
    pub diff_del_bg: Hsla,
    pub diff_del_fg: Hsla,
}

impl T3Palette {
    pub fn for_mode(mode: ThemePreference) -> Self {
        match mode {
            ThemePreference::Dark => Self::dark(),
            ThemePreference::Light => Self::light(),
        }
    }

    /// Official `pingdotgg/t3code` dark theme tokens (`apps/web/src/index.css`):
    /// true `#000000` black canvas & sidebar, `#111113` raised composer/cards,
    /// `#1b1b1e` user bubble, `white/8%` hairlines, `#3b63f6` primary blue.
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg_canvas: rgb(0x000000).into(),
            bg_sidebar: rgb(0x000000).into(),
            bg_titlebar: rgb(0x000000).into(),
            bg_surface: rgb(0x111113).into(),
            bg_surface_elevated: rgb(0x161619).into(),
            bg_message_user: rgb(0x1c1c1f).into(),
            bg_row_hover: rgba(0xf1f3f712).into(),
            bg_row_active: rgba(0xf1f3f71c).into(),
            bg_code: rgb(0x0a0a0c).into(),
            bg_terminal: rgb(0x000000).into(),
            border: rgba(0xffffff14).into(),
            border_subtle: rgba(0xffffff0c).into(),
            border_focus: rgba(0xffffff29).into(),
            text_primary: rgb(0xf1f3f7).into(),
            text_secondary: rgb(0xc4c6ce).into(),
            text_muted: rgb(0x8f8f8f).into(),
            accent: rgb(0x3b63f6).into(),
            accent_soft: rgba(0x3b63f626).into(),
            success: rgb(0x34d399).into(),
            success_soft: rgba(0x10b98122).into(),
            warning: rgb(0xfbbf24).into(),
            warning_soft: rgba(0xf59e0b24).into(),
            danger: rgb(0xf87171).into(),
            danger_soft: rgba(0xef444426).into(),
            purple: rgb(0xe879f9).into(),
            purple_soft: rgba(0xd946ef22).into(),
            diff_add_bg: rgba(0x16a34a26).into(),
            diff_add_fg: rgb(0x4ade80).into(),
            diff_del_bg: rgba(0xdc262626).into(),
            diff_del_fg: rgb(0xf87171).into(),
        }
    }

    /// Official `pingdotgg/t3code` quiet zinc light theme (`zinc-50` sidebar, `#ffffff` canvas).
    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg_canvas: rgb(0xffffff).into(),
            bg_sidebar: rgb(0xfafafa).into(),
            bg_titlebar: rgb(0xffffff).into(),
            bg_surface: rgb(0xf4f4f5).into(),
            bg_surface_elevated: rgb(0xffffff).into(),
            bg_message_user: rgb(0xededf0).into(),
            bg_row_hover: rgb(0xf4f4f5).into(),
            bg_row_active: rgb(0xffffff).into(),
            bg_code: rgb(0xf6f6f8).into(),
            bg_terminal: rgb(0x0b0b0d).into(),
            border: rgb(0xe4e4e7).into(),
            border_subtle: rgb(0xf0f0f2).into(),
            border_focus: rgb(0x3b63f6).into(),
            text_primary: rgb(0x18181b).into(),
            text_secondary: rgb(0x52525b).into(),
            text_muted: rgb(0x71717a).into(),
            accent: rgb(0x3b63f6).into(),
            accent_soft: rgba(0x3b63f61a).into(),
            success: rgb(0x059669).into(),
            success_soft: rgba(0x10b9811c).into(),
            warning: rgb(0xd97706).into(),
            warning_soft: rgba(0xf59e0b1f).into(),
            danger: rgb(0xdc2626).into(),
            danger_soft: rgba(0xef44441f).into(),
            purple: rgb(0xc026d3).into(),
            purple_soft: rgba(0xc026d31a).into(),
            diff_add_bg: rgba(0x16a34a1f).into(),
            diff_add_fg: rgb(0x15803d).into(),
            diff_del_bg: rgba(0xdc26261f).into(),
            diff_del_fg: rgb(0xb91c1c).into(),
        }
    }

    pub fn status_color(&self, status: SessionStatus) -> Hsla {
        match status {
            SessionStatus::Idle => self.text_muted,
            SessionStatus::Thinking => self.purple,
            SessionStatus::Streaming | SessionStatus::RunningTools => self.accent,
            SessionStatus::PendingApproval => self.warning,
            SessionStatus::WaitingUserInput | SessionStatus::PlanReview => self.purple,
            SessionStatus::Error => self.danger,
            SessionStatus::Completed => self.success,
        }
    }

    pub fn syntax_color(&self, scope: TokenScope) -> Hsla {
        if self.is_dark {
            match scope {
                TokenScope::Plain => rgb(0xe4e4ec).into(),
                TokenScope::Keyword => rgb(0xc084fc).into(),
                TokenScope::Type => rgb(0x38bdf8).into(),
                TokenScope::Function => rgb(0x60a5fa).into(),
                TokenScope::String => rgb(0x86efac).into(),
                TokenScope::Number => rgb(0xfdba74).into(),
                TokenScope::Comment => rgb(0x6b7280).into(),
                TokenScope::Operator => rgb(0x94a3b8).into(),
                TokenScope::Property => rgb(0xf9a8d4).into(),
                TokenScope::Macro => rgb(0xfde047).into(),
            }
        } else {
            match scope {
                TokenScope::Plain => rgb(0x1f2937).into(),
                TokenScope::Keyword => rgb(0x7c3aed).into(),
                TokenScope::Type => rgb(0x0284c7).into(),
                TokenScope::Function => rgb(0x2563eb).into(),
                TokenScope::String => rgb(0x15803d).into(),
                TokenScope::Number => rgb(0xc2410c).into(),
                TokenScope::Comment => rgb(0x6b7280).into(),
                TokenScope::Operator => rgb(0x475569).into(),
                TokenScope::Property => rgb(0xbe185d).into(),
                TokenScope::Macro => rgb(0xa16207).into(),
            }
        }
    }

    pub fn terminal_fg(&self, color: TerminalColor) -> Hsla {
        match color {
            TerminalColor::DefaultFg => rgb(0xe4e4ec).into(),
            TerminalColor::DefaultBg => self.bg_terminal,
            TerminalColor::Rgb(r, g, b) => {
                let hex = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                rgb(hex).into()
            }
            TerminalColor::Ansi(idx) => ansi_index_color(idx),
        }
    }
}

fn ansi_index_color(idx: u8) -> Hsla {
    let hex = match idx {
        0 => 0x18181b,
        1 => 0xf87171,
        2 => 0x4ade80,
        3 => 0xfacc15,
        4 => 0x60a5fa,
        5 => 0xc084fc,
        6 => 0x22d3ee,
        7 => 0xe4e4e7,
        8 => 0x71717a,
        9 => 0xfca5a5,
        10 => 0x86efac,
        11 => 0xfde047,
        12 => 0x93c5fd,
        13 => 0xd8b4fe,
        14 => 0x67e8f9,
        15 => 0xffffff,
        _ => 0xd4d4d8,
    };
    rgb(hex).into()
}

/// Synchronizes `gpui-kit`'s global `Theme` tokens with T3 Code's exact palette
/// so every built-in button, input, switch, and title bar matches seamlessly.
pub fn apply_t3_theme(mode: ThemePreference, cx: &mut App) {
    let gpui_mode = match mode {
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::Light => ThemeMode::Light,
    };
    Theme::change(gpui_mode, None, cx);

    let p = T3Palette::for_mode(mode);
    Theme::update(cx, |theme| {
        theme.radius = px(8.0);
        theme.window_radius = px(12.0);
        theme.colors.background = p.bg_canvas;
        theme.colors.foreground = p.text_primary;
        theme.colors.border = p.border;
        theme.colors.window_border = p.border;
        theme.colors.input = p.border;
        theme.colors.title_bar = p.bg_titlebar;
        theme.colors.popover = p.bg_surface_elevated;
        theme.colors.popover_foreground = p.text_primary;
        theme.colors.muted = p.bg_surface;
        theme.colors.muted_foreground = p.text_muted;
        theme.colors.accent = p.bg_row_hover;
        theme.colors.accent_foreground = p.text_primary;
        theme.colors.secondary = p.bg_surface;
        theme.colors.secondary_foreground = p.text_primary;
        theme.colors.primary = p.accent;
        theme.colors.primary_hover = rgb(0x4f75ff).into();
        theme.colors.primary_active = rgb(0x2f54e0).into();
        theme.colors.primary_foreground = rgb(0xffffff).into();
        theme.colors.button_primary = p.accent;
        theme.colors.button_primary_hover = rgb(0x4f75ff).into();
        theme.colors.button_primary_active = rgb(0x2f54e0).into();
        theme.colors.button_primary_foreground = rgb(0xffffff).into();
    });
}
