//! Shared visual palette, zero-box glyphs, terminal sanitization, and offscreen
//! rendering helpers for the `iocraft` inline streaming frontend.

use std::sync::atomic::{AtomicU8, Ordering};

use iocraft::prelude::*;

use crate::interactive::log_sink::strip_ansi_csi;

/// Selectable runtime TUI color themes (Claude Code `/theme` parity).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiThemeKind {
    #[default]
    Dark,
    Light,
    HighContrast,
}

impl UiThemeKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" | "default" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "high-contrast" | "high_contrast" | "hc" | "contrast" => Some(Self::HighContrast),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::HighContrast,
            Self::HighContrast => Self::Dark,
        }
    }
}

/// Active theme color palette resolved at render time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub user_prompt_bg: Color,
    pub code_block_bg: Color,
    pub popup_bg: Color,
    pub popup_selected_bg: Color,
    pub accent_primary: Color,
    pub accent_code: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
}

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);

pub fn active_theme() -> UiThemeKind {
    match ACTIVE_THEME.load(Ordering::Relaxed) {
        1 => UiThemeKind::Light,
        2 => UiThemeKind::HighContrast,
        _ => UiThemeKind::Dark,
    }
}

pub fn set_active_theme(kind: UiThemeKind) {
    let code = match kind {
        UiThemeKind::Dark => 0,
        UiThemeKind::Light => 1,
        UiThemeKind::HighContrast => 2,
    };
    ACTIVE_THEME.store(code, Ordering::Relaxed);
}

pub fn active_palette() -> ThemePalette {
    match active_theme() {
        UiThemeKind::Dark => ThemePalette {
            user_prompt_bg: USER_PROMPT_BG,
            code_block_bg: CODE_BLOCK_BG,
            popup_bg: POPUP_BG,
            popup_selected_bg: POPUP_SELECTED_BG,
            accent_primary: ACCENT_PRIMARY,
            accent_code: ACCENT_CODE,
            text: COLOR_TEXT,
            muted: COLOR_MUTED,
            dim: COLOR_DIM,
        },
        UiThemeKind::Light => ThemePalette {
            user_prompt_bg: Color::Rgb { r: 236, g: 239, b: 244 },
            code_block_bg: Color::Rgb { r: 242, g: 244, b: 248 },
            popup_bg: Color::Rgb { r: 238, g: 241, b: 246 },
            popup_selected_bg: Color::Rgb { r: 208, g: 222, b: 244 },
            accent_primary: Color::Rgb { r: 176, g: 94, b: 18 },
            accent_code: Color::Rgb { r: 24, g: 98, b: 168 },
            text: Color::Rgb { r: 24, g: 28, b: 36 },
            muted: Color::Rgb { r: 86, g: 94, b: 110 },
            dim: Color::Rgb { r: 138, g: 146, b: 162 },
        },
        UiThemeKind::HighContrast => ThemePalette {
            user_prompt_bg: Color::Rgb { r: 24, g: 24, b: 28 },
            code_block_bg: Color::Rgb { r: 14, g: 14, b: 18 },
            popup_bg: Color::Rgb { r: 16, g: 16, b: 20 },
            popup_selected_bg: Color::Rgb { r: 0, g: 92, b: 168 },
            accent_primary: Color::Rgb { r: 255, g: 196, b: 64 },
            accent_code: Color::Rgb { r: 112, g: 224, b: 255 },
            text: Color::Rgb { r: 255, g: 255, b: 255 },
            muted: Color::Rgb { r: 196, g: 204, b: 218 },
            dim: Color::Rgb { r: 128, g: 138, b: 156 },
        },
    }
}

/// Left vertical accent bar used instead of closed four-sided boxes.
pub const LEFT_ACCENT_BAR: &str = "▎";
/// Horizontal hairline glyph for the minimal composer top/bottom rules.
pub const HAIRLINE_CHAR: char = '─';
/// Braille spinner frames for active tool execution.
pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Breathing glyph for thinking/reasoning summaries.
pub const THINKING_GLYPH: &str = "✻";
/// Status dot glyph for finalized tool-call cards.
pub const DOT_GLYPH: &str = "●";
/// User prompt chevron.
pub const PROMPT_GLYPH: &str = "❯ ";

/// Soft charcoal tint behind user prompt blocks.
pub const USER_PROMPT_BG: Color = Color::Rgb { r: 38, g: 41, b: 48 };
/// Subtle dark surface behind fenced code blocks (copy-friendly, zero left bars).
pub const CODE_BLOCK_BG: Color = Color::Rgb { r: 28, g: 31, b: 38 };
/// Soft dark-green background for added diff lines.
pub const DIFF_ADD_BG: Color = Color::Rgb { r: 20, g: 46, b: 30 };
/// Soft dark-red background for removed diff lines.
pub const DIFF_DEL_BG: Color = Color::Rgb { r: 56, g: 24, b: 28 };
/// High-risk approval banner red background.
pub const HIGH_RISK_BG: Color = Color::Rgb { r: 158, g: 34, b: 38 };
/// Selected popup row tint.
pub const POPUP_SELECTED_BG: Color = Color::Rgb { r: 52, g: 64, b: 84 };
/// Subtle popup panel tint.
pub const POPUP_BG: Color = Color::Rgb { r: 30, g: 34, b: 42 };

/// Primary warm accent (prompt chevron, headings, active labels).
pub const ACCENT_PRIMARY: Color = Color::Rgb { r: 217, g: 148, b: 84 };
/// Secondary cool accent (inline code, language tag, file paths).
pub const ACCENT_CODE: Color = Color::Rgb { r: 130, g: 196, b: 238 };
/// Paste capsule badge accent.
pub const ACCENT_PILL: Color = Color::Rgb { r: 198, g: 154, b: 242 };
/// Success emerald green.
pub const COLOR_SUCCESS: Color = Color::Rgb { r: 92, g: 204, b: 126 };
/// Warning / Standard approval amber.
pub const COLOR_WARN: Color = Color::Rgb { r: 235, g: 179, b: 68 };
/// Error / High-risk crimson.
pub const COLOR_ERROR: Color = Color::Rgb { r: 235, g: 92, b: 96 };
/// Primary readable foreground.
pub const COLOR_TEXT: Color = Color::Rgb { r: 228, g: 232, b: 240 };
/// Muted secondary text (timings, summaries, HUD).
pub const COLOR_MUTED: Color = Color::Rgb { r: 138, g: 146, b: 162 };
/// Subtle structural hairline / left bar.
pub const COLOR_DIM: Color = Color::Rgb { r: 78, g: 85, b: 98 };

/// Strips ANSI/OSC escape sequences and unsafe C0/C1/bidi control characters so
/// untrusted model/tool output can never corrupt terminal cells or inject CSI.
pub fn sanitize_terminal_text(raw: &str) -> String {
    let stripped = strip_ansi_csi(raw);
    let mut out = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        match ch {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            c if c.is_control()
                || matches!(
                    c,
                    '\u{2028}'
                        | '\u{2029}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                ) => {}
            c => out.push(c),
        }
    }
    out
}

/// Formats a millisecond duration into a compact human label (`120ms`, `2.4s`).
pub fn format_elapsed_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

/// Builds a horizontal hairline string of `width` box-drawing characters.
pub fn hairline(width: usize) -> String {
    let n = width.max(1);
    std::iter::repeat_n(HAIRLINE_CHAR, n).collect()
}

/// Renders an `iocraft` element offscreen at `width` columns into an ANSI-styled
/// string suitable for committing to native scrollback via `StdoutHandle::println`.
pub fn render_element_to_ansi(el: &mut AnyElement<'_>, width: usize) -> String {
    let canvas = el.render(Some(width.max(1)));
    let mut buf = Vec::new();
    let _ = canvas.write_ansi(&mut buf);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    while text.ends_with('\n') || text.ends_with('\r') {
        text.pop();
    }
    text
}

/// Renders an `iocraft` element offscreen at `width` columns into plain unstyled text.
pub fn render_element_to_plain(el: &mut AnyElement<'_>, width: usize) -> String {
    let canvas = el.render(Some(width.max(1)));
    canvas.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_kind_parses_cycles_and_switches_palette() {
        assert_eq!(UiThemeKind::parse("dark"), Some(UiThemeKind::Dark));
        assert_eq!(UiThemeKind::parse("light"), Some(UiThemeKind::Light));
        assert_eq!(UiThemeKind::parse("hc"), Some(UiThemeKind::HighContrast));
        assert_eq!(UiThemeKind::parse("bogus"), None);

        let saved = active_theme();
        set_active_theme(UiThemeKind::Light);
        assert_eq!(active_theme(), UiThemeKind::Light);
        assert_ne!(active_palette().text, COLOR_TEXT);

        set_active_theme(UiThemeKind::HighContrast);
        assert_eq!(active_palette().text, Color::Rgb { r: 255, g: 255, b: 255 });

        set_active_theme(saved);
    }
}
