use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, px, rgb, rgba};

use crate::domain::{SessionStatus, ThemePreference};
use crate::infra::config::{UI_FONT_SIZE_DEFAULT, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN};
use crate::infra::syntax::TokenScope;
use crate::infra::terminal::TerminalColor;

#[derive(Clone, Copy, Debug)]
pub struct T3Palette {
    pub is_dark: bool,
    pub ui_scale: f32,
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
    pub on_accent: Hsla,
    pub accent_soft: Hsla,
    pub brand_peach: Hsla,
    pub brand_mocha: Hsla,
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
        Self::for_resolved_dark(mode.resolve_dark(false))
    }

    pub fn for_resolved_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Applies the user's configured UI font size (`12.0..=19.0`) as the global scale factor.
    /// At default (`14.0px`), `ui_scale` is exactly `1.0` so every typography & icon token renders
    /// at its exact designed size with zero double-scaling against `rem_size = 16.0px`.
    #[must_use]
    pub fn with_font_size(mut self, font_size_ui: f32) -> Self {
        let clamped = if font_size_ui.is_finite() {
            font_size_ui.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
        } else {
            UI_FONT_SIZE_DEFAULT
        };
        self.ui_scale = clamped / UI_FONT_SIZE_DEFAULT;
        self
    }

    /// Scales a baseline font size (`14.0px` default reference) by the active UI font size setting.
    #[must_use]
    pub fn fs(&self, base_px: f32) -> Pixels {
        px(((base_px * self.ui_scale) * 2.0).round() / 2.0)
    }

    /// Scales a baseline icon size proportionally with `ui_scale` (no extra distortion multiplier).
    #[must_use]
    pub fn icon(&self, base_px: f32) -> Pixels {
        px((base_px * self.ui_scale).round())
    }

    /// QioQio Midnight (Warm Native Tech default dark theme):
    /// warm ink-charcoal canvas `#15181D`, `#191C21` rail/sidebar, `#20242B` surface,
    /// `#F3ECE3` ivory primary text, `#78B4E5` cat-eye blue primary accent.
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            ui_scale: 1.0,
            bg_canvas: rgb(0x15181D).into(),
            bg_sidebar: rgb(0x191C21).into(),
            bg_titlebar: rgb(0x191C21).into(),
            bg_surface: rgb(0x20242B).into(),
            bg_surface_elevated: rgb(0x292E36).into(),
            bg_message_user: rgb(0x232830).into(),
            bg_row_hover: rgb(0x252A31).into(),
            bg_row_active: rgb(0x2A303A).into(),
            bg_code: rgb(0x111419).into(),
            bg_terminal: rgb(0x111419).into(),
            border: rgb(0x3D424B).into(),
            border_subtle: rgb(0x2B3037).into(),
            border_focus: rgb(0x78B4E5).into(),
            text_primary: rgb(0xF3ECE3).into(),
            text_secondary: rgb(0xBFC1C6).into(),
            text_muted: rgb(0x969BA3).into(),
            accent: rgb(0x78B4E5).into(),
            on_accent: rgb(0x141A20).into(),
            accent_soft: rgb(0x263748).into(),
            brand_peach: rgb(0xEAB0A3).into(),
            brand_mocha: rgb(0xB39583).into(),
            success: rgb(0x4ADE80).into(),
            success_soft: rgba(0x4ADE8020).into(),
            warning: rgb(0xFBBF24).into(),
            warning_soft: rgba(0xFBBF2422).into(),
            danger: rgb(0xF87171).into(),
            danger_soft: rgba(0xF8717122).into(),
            purple: rgb(0xC084FC).into(),
            purple_soft: rgba(0xC084FC22).into(),
            diff_add_bg: rgba(0x16A34A22).into(),
            diff_add_fg: rgb(0x4ADE80).into(),
            diff_del_bg: rgba(0xDC262622).into(),
            diff_del_fg: rgb(0xF87171).into(),
        }
    }

    /// QioQio Cream (Warm Native Tech light theme):
    /// warm paper cream `#FAF7F2` canvas, `#F1ECE5` rail/sidebar, `#FFFCF8` surface,
    /// `#22252C` ink text, `#326DA0` cat-eye blue primary accent.
    pub fn light() -> Self {
        Self {
            is_dark: false,
            ui_scale: 1.0,
            bg_canvas: rgb(0xFAF7F2).into(),
            bg_sidebar: rgb(0xF1ECE5).into(),
            bg_titlebar: rgb(0xF1ECE5).into(),
            bg_surface: rgb(0xFFFCF8).into(),
            bg_surface_elevated: rgb(0xFFFFFF).into(),
            bg_message_user: rgb(0xEFEAE2).into(),
            bg_row_hover: rgb(0xEAE5DD).into(),
            bg_row_active: rgb(0xE4DDD3).into(),
            bg_code: rgb(0xE9E2D7).into(),
            bg_terminal: rgb(0x15181D).into(),
            border: rgb(0xDCD3C9).into(),
            border_subtle: rgb(0xE9E2D9).into(),
            border_focus: rgb(0x326DA0).into(),
            text_primary: rgb(0x22252C).into(),
            text_secondary: rgb(0x545B65).into(),
            text_muted: rgb(0x62666C).into(),
            accent: rgb(0x326DA0).into(),
            on_accent: rgb(0xFFFFFF).into(),
            accent_soft: rgb(0xE3EDF5).into(),
            brand_peach: rgb(0xF1B1A4).into(),
            brand_mocha: rgb(0x805D50).into(),
            success: rgb(0x15803D).into(),
            success_soft: rgba(0x15803D1A).into(),
            warning: rgb(0xB45309).into(),
            warning_soft: rgba(0xB453091A).into(),
            danger: rgb(0xDC2626).into(),
            danger_soft: rgba(0xDC26261A).into(),
            purple: rgb(0x7E22CE).into(),
            purple_soft: rgba(0x7E22CE1A).into(),
            diff_add_bg: rgba(0x15803D1A).into(),
            diff_add_fg: rgb(0x15803D).into(),
            diff_del_bg: rgba(0xDC26261A).into(),
            diff_del_fg: rgb(0xB91C1C).into(),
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

/// Updates `gpui-kit`'s global `Theme` font sizes to match the configured UI font size.
pub fn apply_ui_font_size(font_size_ui: f32, cx: &mut App) {
    let clamped = if font_size_ui.is_finite() {
        font_size_ui.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
    } else {
        UI_FONT_SIZE_DEFAULT
    };
    let mono = (clamped - 1.0).max(11.0);
    Theme::update(cx, |theme| {
        theme.font_size = px(clamped);
        theme.mono_font_size = px(mono);
    });
}

/// Computes the GPUI `window.set_rem_size(...)` value for `font_size_ui`:
/// anchored at standard `16.0px` at default `14.0px` so Tailwind spacing and fixed chrome stay
/// balanced across macOS Retina and Linux, scaling gently when the user adjusts font size.
#[must_use]
pub fn rem_size_for_ui_font(font_size_ui: f32) -> Pixels {
    let clamped = if font_size_ui.is_finite() {
        font_size_ui.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
    } else {
        UI_FONT_SIZE_DEFAULT
    };
    let scale = clamped / UI_FONT_SIZE_DEFAULT;
    let gentle_rem = (16.0 * (1.0 + (scale - 1.0) * 0.65)).clamp(14.5, 20.0);
    px((gentle_rem * 2.0).round() / 2.0)
}

/// Synchronizes `gpui-kit 0.11.0`'s native global `Theme` tokens with QioQio Midnight
/// (dark) or QioQio Cream (light) so every built-in button, input, switch, sidebar, and
/// title bar shares one authoritative Warm Native Tech palette.
pub fn apply_t3_theme(mode: ThemePreference, cx: &mut App) {
    let is_dark = mode.resolve_dark(false);
    apply_t3_theme_resolved(is_dark, cx);
}

pub fn apply_t3_theme_resolved(is_dark: bool, cx: &mut App) {
    let gpui_mode = if is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(gpui_mode, None, cx);

    let p = T3Palette::for_resolved_dark(is_dark);
    let (primary_hover, primary_active, danger_bg, danger_hover, danger_fg) = if p.is_dark {
        (
            rgb(0x8FC2EC).into(),
            rgb(0x63A4DA).into(),
            rgba(0xF8717126).into(),
            rgba(0xF8717138).into(),
            rgb(0xFCA5A5).into(),
        )
    } else {
        (
            rgb(0x295D8B).into(),
            rgb(0x214D74).into(),
            rgba(0xDC26261A).into(),
            rgba(0xDC262629).into(),
            rgb(0xB91C1C).into(),
        )
    };
    Theme::update(cx, |theme| {
        theme.radius = px(6.0);
        theme.window_radius = px(10.0);
        theme.colors.background = p.bg_canvas;
        theme.colors.foreground = p.text_primary;
        theme.colors.sidebar = p.bg_sidebar;
        theme.colors.sidebar_border = p.border_subtle;
        theme.colors.sidebar_foreground = p.text_primary;
        theme.colors.sidebar_accent = p.bg_row_hover;
        theme.colors.sidebar_accent_foreground = p.text_primary;
        theme.colors.border = p.border;
        theme.colors.window_border = p.border;
        theme.colors.input = p.border;
        theme.colors.title_bar = p.bg_titlebar;
        theme.colors.title_bar_border = p.border_subtle;
        theme.colors.group_box = p.bg_surface;
        theme.colors.group_box_foreground = p.text_primary;
        theme.colors.popover = p.bg_surface_elevated;
        theme.colors.popover_foreground = p.text_primary;
        theme.colors.muted = p.bg_surface;
        theme.colors.muted_foreground = p.text_muted;
        theme.colors.accent = p.bg_row_hover;
        theme.colors.accent_foreground = p.text_primary;
        theme.colors.secondary = p.bg_surface;
        theme.colors.secondary_hover = p.bg_row_hover;
        theme.colors.secondary_foreground = p.text_primary;
        theme.colors.primary = p.accent;
        theme.colors.primary_hover = primary_hover;
        theme.colors.primary_active = primary_active;
        theme.colors.primary_foreground = p.on_accent;
        theme.colors.button_primary = p.accent;
        theme.colors.button_primary_hover = primary_hover;
        theme.colors.button_primary_active = primary_active;
        theme.colors.button_primary_foreground = p.on_accent;
        theme.colors.ring = p.accent;
        theme.colors.success = p.success;
        theme.colors.warning = p.warning;
        theme.colors.danger = p.danger;
        theme.colors.danger_foreground = danger_fg;
        theme.colors.button_danger = danger_bg;
        theme.colors.button_danger_hover = danger_hover;
        theme.colors.button_danger_active = danger_hover;
        theme.colors.button_danger_foreground = danger_fg;
        theme.colors.info = p.accent;
    });
}
