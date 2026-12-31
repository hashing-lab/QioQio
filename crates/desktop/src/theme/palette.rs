use std::sync::{Mutex, OnceLock};

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Font, Hsla, Pixels, TextRun, Window, black, px, rgb, rgba};

use crate::domain::{ResolvedTheme, SessionStatus, ThemePreference};
use crate::infra::config::{
    CODE_FONT_SIZE_DEFAULT, CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, UI_FONT_SIZE_DEFAULT,
    UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN,
};
use crate::infra::syntax::TokenScope;
use crate::infra::terminal::TerminalColor;
use crate::theme::{CodeThemePalette, CodeThemePreference};

/// Single source of truth for all desktop typography sizes, derived strictly from the active
/// `font_size_ui` setting (`14 / 16 / 18 / 20`, default `16.0px`).
///
/// Every view in `crates/desktop/src/ui/` MUST read text sizes from `palette.fonts.*` or
/// `palette.fs(...)` — never raw `.text_xs()` / `.text_sm()` / `.text_size(px(...))` — so the
/// entire interface scales in complete lockstep.
#[derive(Clone, Copy, Debug)]
pub struct UiTypography {
    /// Configured base UI font size (`14.0..=20.0`, default `16.0`).
    pub base_px: f32,
    /// Scale multiplier relative to the `14.0px` compact design baseline.
    pub scale: f32,
    /// Micro badges, keyboard hints, timestamps (`11.0px` @ 14, `12.5px` @ 16).
    pub micro: Pixels,
    /// Compact labels, captions, empty states, secondary metadata (`12.0px` @ 14, `13.5px` @ 16).
    pub xs: Pixels,
    /// Standard UI controls, list items, tabs, breadcrumbs (`13.0px` @ 14, `15.0px` @ 16).
    pub sm: Pixels,
    /// Primary body copy & chat prose (`14.0px` @ 14, `16.0px` @ 16).
    pub body: Pixels,
    /// Section / modal titles (`16.0px` @ 14, `18.5px` @ 16).
    pub lg: Pixels,
    /// Empty-thread hero headline (`24.0px` @ 14, `27.5px` @ 16).
    pub hero: Pixels,
    /// Monospace code & terminal (`13.0px` @ 14, `14.5px` @ 16).
    pub code: Pixels,
}

impl UiTypography {
    #[must_use]
    pub fn from_ui_font_size(font_size_ui: f32) -> Self {
        let clamped = if font_size_ui.is_finite() {
            font_size_ui.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
        } else {
            UI_FONT_SIZE_DEFAULT
        };
        let scale = clamped / 14.0;
        let step = |base: f32| px(((base * scale) * 2.0).round() / 2.0);
        Self {
            base_px: clamped,
            scale,
            micro: step(10.5),
            xs: step(12.0),
            sm: step(13.0),
            body: px(clamped),
            lg: step(16.0),
            hero: step(24.0),
            code: px(((clamped - 1.5).max(12.0) * 2.0).round() / 2.0),
        }
    }

    #[must_use]
    pub fn scaled(&self, base_px: f32) -> Pixels {
        px(((base_px * self.scale) * 2.0).round() / 2.0)
    }
}

const DEFAULT_MONO_FONT_FALLBACK: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

const PREFERRED_MONO_CANDIDATES: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "SF Mono",
    "Hack",
    "Menlo",
    "Fira Code",
    "Source Code Pro",
    "Adwaita Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Consolas",
    "Noto Sans Mono",
    "Noto Sans Mono CJK SC",
];

fn intern_font_str(name: &str) -> &'static str {
    static INTERN_CACHE: OnceLock<Mutex<Vec<&'static str>>> = OnceLock::new();
    let mut guard = INTERN_CACHE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap();
    if let Some(&existing) = guard.iter().find(|s| **s == name) {
        return existing;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    guard.push(leaked);
    leaked
}

fn find_static_installed_font(name: &str, installed: &[String]) -> Option<&'static str> {
    installed
        .iter()
        .find(|f| f.eq_ignore_ascii_case(name))
        .map(|s| intern_font_str(s))
}

/// Returns all installed monospace font candidates on the current OS, ordered cleanly by quality.
#[must_use]
pub fn available_mono_fonts(cx: &App) -> Vec<&'static str> {
    let installed = super::font_resolver::installed_font_names(cx);
    let mut out = Vec::new();
    for &cand in PREFERRED_MONO_CANDIDATES {
        if let Some(exact) = find_static_installed_font(cand, &installed)
            && !out.contains(&exact)
        {
            out.push(exact);
        }
    }
    if out.is_empty()
        && let Some(exact) = find_static_installed_font(".SystemUIFont", &installed)
    {
        out.push(exact);
    }
    out
}

/// Resolves an installed monospace font family for code blocks, diffs, file previews, and terminals.
/// Never returns an uninstalled family name (prevents GPUI text layout panics).
#[must_use]
pub fn resolve_mono_font_family(preferred: Option<&str>, cx: &App) -> &'static str {
    let installed = super::font_resolver::installed_font_names(cx);
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && let Some(exact) = find_static_installed_font(pref, &installed)
    {
        return exact;
    }
    if let Some(&first) = available_mono_fonts(cx).first() {
        return first;
    }
    let fallback = cx.theme().mono_font_family.to_string();
    intern_font_str(&fallback)
}

/// Shared control dimensions that scale gently with the active UI font size (`font_size_ui`)
/// so compact toolbars (`26px` @ 16px), default buttons/selects/steppers (`30px`), and large
/// dialog CTAs (`36px`) stay balanced at every zoom/font preset (`14..=20px`).
#[derive(Clone, Copy, Debug)]
pub struct ControlMetrics {
    pub compact_h: Pixels,
    pub default_h: Pixels,
    pub large_h: Pixels,
    pub radius_sm: Pixels,
    pub radius_md: Pixels,
    pub radius_lg: Pixels,
    pub icon_sm: Pixels,
    pub icon_md: Pixels,
    pub chevron_sz: Pixels,
}

impl ControlMetrics {
    #[must_use]
    pub fn from_ui_scale(ui_scale: f32) -> Self {
        let gentle = 1.0 + (ui_scale - 1.0) * 0.55;
        let round_px = |base: f32| px((base * gentle).round());
        Self {
            compact_h: round_px(26.0),
            default_h: round_px(30.0),
            large_h: round_px(36.0),
            radius_sm: px(5.0),
            radius_md: px(6.0),
            radius_lg: px(8.0),
            icon_sm: round_px(13.5),
            icon_md: round_px(15.0),
            chevron_sz: round_px(12.0),
        }
    }
}

/// Calibrated per-em vertical visual-center shift (`y_visual_center - y_box_center`) caused by
/// GPUI's `padding_top = (line_height - ascent - descent) / 2` baseline placement.
///
/// Positive values indicate that glyph optical centers sit *below* the flexbox box vertical center
/// (most noticeably with CJK fonts whose `hhea.ascent` reserves tall headroom for diacritics),
/// so single-line labels paired with icons shift upward by `-offset` to share the same centerline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpticalTextMetrics {
    /// Downward optical center shift as a fraction of `font_size` for pure Latin lines.
    pub latin_offset_em: f32,
    /// Downward optical center shift as a fraction of `font_size` for lines containing CJK glyphs.
    pub cjk_offset_em: f32,
}

impl Default for OpticalTextMetrics {
    fn default() -> Self {
        Self {
            latin_offset_em: 0.0,
            // Overridden on the first frame by `probe_optical_text_metrics` from live font metrics.
            cjk_offset_em: if cfg!(target_os = "macos") { 0.0 } else { 0.09 },
        }
    }
}

/// Returns `true` when `text` contains any CJK / fullwidth character that causes GPUI's shaper to
/// pull in the CJK fallback font's line metrics (`max_ascent` / `max_descent`).
#[must_use]
pub fn text_contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x2E80..=0x2EFF   // CJK Radicals Supplement
                | 0x3000..=0x303F // CJK Symbols and Punctuation
                | 0x3040..=0x30FF // Hiragana & Katakana
                | 0x3100..=0x312F // Bopomofo
                | 0x3200..=0x33FF // Enclosed CJK & Compatibility
                | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
                | 0x4E00..=0x9FFF // CJK Unified Ideographs
                | 0xAC00..=0xD7AF // Hangul Syllables
                | 0xF900..=0xFAFF // CJK Compatibility Ideographs
                | 0xFE30..=0xFE4F // CJK Compatibility Forms
                | 0xFF00..=0xFFEF // Halfwidth and Fullwidth Forms
                | 0x20000..=0x2CEAF // CJK Extensions B-E
        )
    })
}

/// Probes the active UI font stack via GPUI's `TextSystem` to measure the exact optical vertical
/// center drift for pure-Latin and CJK-bearing single-line text on the current host OS and fonts.
#[must_use]
pub fn probe_optical_text_metrics(
    resolved_ui: &super::typography::ResolvedUiTypography,
    window: &Window,
) -> OpticalTextMetrics {
    const PROBE_PX: f32 = 100.0;
    const CJK_VISUAL_MID_EM: f32 = 0.365;
    let probe_size = px(PROBE_PX);
    let font = Font {
        family: resolved_ui.primary_family.clone().into(),
        fallbacks: resolved_ui.gpui_font_fallbacks(),
        ..Default::default()
    };
    let text_system = window.text_system();

    let latin_sample = "Hx";
    let latin_run = TextRun {
        len: latin_sample.len(),
        font: font.clone(),
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let latin_line = text_system.shape_line(latin_sample.into(), probe_size, &[latin_run], None);
    let latin_baseline_below_mid =
        (f32::from(latin_line.ascent) - f32::from(latin_line.descent)) * 0.5 / PROBE_PX;
    let primary_font_id = text_system.resolve_font(&font);
    let cap_h_em = f32::from(text_system.cap_height(primary_font_id, probe_size)) / PROBE_PX;
    let latin_visual_mid_em = if (0.55..=0.85).contains(&cap_h_em) {
        cap_h_em * 0.5
    } else {
        0.36
    };
    let latin_offset_em = if latin_baseline_below_mid.is_finite() {
        (latin_baseline_below_mid - latin_visual_mid_em).clamp(-0.08, 0.14)
    } else {
        0.0
    };

    let cjk_sample = "测试";
    let cjk_run = TextRun {
        len: cjk_sample.len(),
        font,
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let cjk_line = text_system.shape_line(cjk_sample.into(), probe_size, &[cjk_run], None);
    let cjk_baseline_below_mid =
        (f32::from(cjk_line.ascent) - f32::from(cjk_line.descent)) * 0.5 / PROBE_PX;
    let cjk_offset_em = if cjk_baseline_below_mid.is_finite() && cjk_baseline_below_mid > 0.05 {
        (cjk_baseline_below_mid - CJK_VISUAL_MID_EM).clamp(-0.08, 0.16)
    } else {
        latin_offset_em
    };

    OpticalTextMetrics {
        latin_offset_em,
        cjk_offset_em,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DesktopPalette {
    pub theme: ResolvedTheme,
    pub is_dark: bool,
    pub ui_scale: f32,
    pub fonts: UiTypography,
    pub controls: ControlMetrics,
    pub optical_text: OpticalTextMetrics,
    pub code_theme: CodeThemePalette,
    pub mono_font_family: &'static str,
    pub code_font_size: Pixels,
    pub bg_canvas: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_titlebar: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_elevated: Hsla,
    pub bg_message_user: Hsla,
    pub bg_row_hover: Hsla,
    pub bg_row_active: Hsla,
    pub bg_code: Hsla,
    pub bg_code_inline: Hsla,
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
    pub status_running: Hsla,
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

impl DesktopPalette {
    /// Shared backdrop for task-blocking desktop overlays (including Kit dialogs).
    pub fn modal_scrim(&self) -> Hsla {
        rgba(if self.is_dark { 0x0000008C } else { 0x00000066 }).into()
    }

    /// Search dims the workspace less than a dialog that blocks the current task.
    pub fn search_scrim(&self) -> Hsla {
        rgba(if self.is_dark { 0x00000070 } else { 0x00000038 }).into()
    }

    /// Keep image pixels legible regardless of the app theme or image luminance.
    pub fn lightbox_scrim(&self) -> Hsla {
        rgba(0x000000c2).into()
    }

    pub fn for_mode(mode: ThemePreference) -> Self {
        Self::for_preference(mode, false)
    }

    pub fn for_preference(mode: ThemePreference, system_is_dark: bool) -> Self {
        Self::for_resolved(mode.resolve(system_is_dark))
    }

    pub fn for_resolved(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Light => Self::classic_light(),
            ResolvedTheme::Night => Self::classic_night(),
            ResolvedTheme::QioQioCream => Self::qioqio_cream(),
            ResolvedTheme::QioQioMidnight => Self::qioqio_midnight(),
        }
    }

    pub fn for_resolved_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::qioqio_midnight()
        } else {
            Self::qioqio_cream()
        }
    }

    /// Applies the user's configured UI font size (`14.0..=20.0`, default `16.0`) as the single
    /// authoritative typography & icon scale across the entire desktop app.
    #[must_use]
    pub fn with_font_size(mut self, font_size_ui: f32) -> Self {
        let fonts = UiTypography::from_ui_font_size(font_size_ui);
        self.ui_scale = fonts.scale;
        self.fonts = fonts;
        self.controls = ControlMetrics::from_ui_scale(fonts.scale);
        self
    }

    /// Applies independent code syntax highlighting theme, monospace family, and code font size
    /// decoupled from the application UI theme.
    #[must_use]
    pub fn with_code_appearance(
        mut self,
        code_theme_pref: CodeThemePreference,
        mono_font_family: &'static str,
        font_size_code: f32,
    ) -> Self {
        let resolved_id = code_theme_pref.resolve(self.theme);
        let code_theme = resolved_id.palette();
        let clamped_code = if font_size_code.is_finite() {
            font_size_code.clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX)
        } else {
            CODE_FONT_SIZE_DEFAULT
        };
        self.code_theme = code_theme;
        self.bg_code = code_theme.bg;
        self.mono_font_family = mono_font_family;
        self.code_font_size = px((clamped_code * 2.0).round() / 2.0);
        self.fonts.code = self.code_font_size;
        self
    }

    /// Applies runtime-probed optical text vertical alignment metrics for the active UI font stack.
    #[must_use]
    pub fn with_optical_text_metrics(mut self, optical_text: OpticalTextMetrics) -> Self {
        self.optical_text = optical_text;
        self
    }

    /// Returns the upward optical shift (`>= 0` lifts text upward via `relative().top(-dy)`)
    /// needed so a single-line text label shares the exact horizontal centerline of adjacent icons.
    #[must_use]
    pub fn text_optical_y_offset(&self, text: &str, font_size: Pixels) -> Pixels {
        let ratio = if text_contains_cjk(text) {
            self.optical_text.cjk_offset_em
        } else {
            self.optical_text.latin_offset_em
        };
        let raw = f32::from(font_size) * ratio;
        if raw.abs() < 0.25 {
            Pixels::ZERO
        } else {
            px(raw)
        }
    }

    /// Scales a baseline font size (`14.0px` compact baseline) by the active UI font size setting.
    #[must_use]
    pub fn fs(&self, base_px: f32) -> Pixels {
        self.fonts.scaled(base_px)
    }

    /// Scales a baseline icon size gently with the active UI font size setting.
    #[must_use]
    pub fn icon(&self, base_px: f32) -> Pixels {
        let gentle = 1.0 + (self.ui_scale - 1.0) * 0.6;
        px((base_px * gentle).round())
    }

    /// Relaxed editorial body ink (~10% softer than `text_primary`, >10:1 WCAG AAA contrast)
    /// so Markdown headings and bold emphasis stand out crisply without glare or halation.
    #[must_use]
    pub fn prose_body_fg(&self) -> Hsla {
        match self.theme {
            ResolvedTheme::Light => rgb(0x2D3138).into(),
            ResolvedTheme::QioQioCream => rgb(0x2F333C).into(),
            ResolvedTheme::QioQioMidnight => rgb(0xDCD6CC).into(),
            ResolvedTheme::Night => rgb(0xD5D9E0).into(),
        }
    }

    /// Unmistakable, calm clickable link color across all theme families (including
    /// monochrome Classic Light / Night where `accent` is graphite or silver).
    #[must_use]
    pub fn markdown_link_fg(&self) -> Hsla {
        match self.theme {
            ResolvedTheme::Light => rgb(0x1D5FA7).into(),
            ResolvedTheme::QioQioCream => self.accent,
            ResolvedTheme::Night => rgb(0x6CB4EE).into(),
            ResolvedTheme::QioQioMidnight => self.accent,
        }
    }

    /// Proportional monospace size for inline code pills (`~0.80x` of the enclosing prose size,
    /// rounded to `0.5px`) so wide monospace glyphs do not visually overpower CJK/Latin prose.
    #[must_use]
    pub fn inline_code_font_size(&self, enclosing: Pixels) -> Pixels {
        let scaled = (f32::from(enclosing) * 0.80).max(10.5);
        px((scaled * 2.0).round() / 2.0)
    }

    /// Subtle borderless pill fill for inline Markdown code spans.
    #[must_use]
    pub fn inline_code_bg(&self) -> Hsla {
        match self.theme {
            ResolvedTheme::Light => rgb(0xEEF2F7).into(),
            ResolvedTheme::QioQioCream => rgb(0xEFEAE2).into(),
            ResolvedTheme::QioQioMidnight => rgb(0x232B36).into(),
            ResolvedTheme::Night => rgb(0x1D222C).into(),
        }
    }

    /// Refined low-saturation code ink for inline Markdown code spans.
    #[must_use]
    pub fn inline_code_fg(&self) -> Hsla {
        match self.theme {
            ResolvedTheme::Light => rgb(0x2E4A6B).into(),
            ResolvedTheme::QioQioCream => rgb(0x2A4F70).into(),
            ResolvedTheme::QioQioMidnight => rgb(0xA9C8E8).into(),
            ResolvedTheme::Night => rgb(0xB3CCE6).into(),
        }
    }

    /// Companion surface fill for persistent right-side floating workspace panels (Summary & Outline),
    /// matching the theme's primary card/composer surface (`bg_surface`) so panels stay light,
    /// airy, and cohesive with the workspace instead of glaring cold white or dark muddy beige.
    #[must_use]
    pub fn floating_panel_bg(&self) -> Hsla {
        self.bg_surface
    }

    /// Elevated fill for the active segment inside a recessed `segmented_control` track so the
    /// chosen option stays unmistakable in both light and dark themes (including inside modals).
    #[must_use]
    pub fn segmented_active_bg(&self) -> Hsla {
        match self.theme {
            ResolvedTheme::QioQioMidnight => rgb(0x363E4A).into(),
            ResolvedTheme::Night => rgb(0x2D3036).into(),
            ResolvedTheme::QioQioCream | ResolvedTheme::Light => self.bg_surface_elevated,
        }
    }

    /// Crisp 1px border around the active segment inside a recessed `segmented_control` track.
    #[must_use]
    pub fn segmented_active_border(&self) -> Hsla {
        if self.is_dark {
            rgba(0xFFFF_FF26).into()
        } else {
            self.border
        }
    }

    /// Subtle outer rim border for secondary buttons on dark elevated surfaces so buttons
    /// never melt into modal cards or inspector backgrounds.
    #[must_use]
    pub fn dark_secondary_button_border(&self) -> Hsla {
        rgba(0xFFFF_FF1E).into()
    }

    /// QioQio Midnight (Signature Dark): warm graphite `#15181D` canvas, `#191C21` sidebar,
    /// `#20242B` card surface, `#292E36` elevated, `#F3ECE3` ivory text, `#78B4E5` Qio Blue accent.
    pub fn qioqio_midnight() -> Self {
        let fonts = UiTypography::from_ui_font_size(UI_FONT_SIZE_DEFAULT);
        let controls = ControlMetrics::from_ui_scale(fonts.scale);
        let code_theme = CodeThemePreference::Auto
            .resolve(ResolvedTheme::QioQioMidnight)
            .palette();
        Self {
            theme: ResolvedTheme::QioQioMidnight,
            is_dark: true,
            ui_scale: fonts.scale,
            fonts,
            controls,
            optical_text: OpticalTextMetrics::default(),
            code_theme,
            mono_font_family: DEFAULT_MONO_FONT_FALLBACK,
            code_font_size: px(CODE_FONT_SIZE_DEFAULT),
            bg_canvas: rgb(0x15181D).into(),
            bg_sidebar: rgb(0x191C21).into(),
            bg_titlebar: rgb(0x15181D).into(),
            bg_surface: rgb(0x20242B).into(),
            bg_surface_elevated: rgb(0x292E36).into(),
            bg_message_user: rgb(0x252A31).into(),
            bg_row_hover: rgb(0x252A31).into(),
            bg_row_active: rgb(0x263748).into(),
            bg_code: code_theme.bg,
            bg_code_inline: rgb(0x272D37).into(),
            bg_terminal: rgb(0x12151A).into(),
            border: rgb(0x3D424B).into(),
            border_subtle: rgb(0x2B3037).into(),
            border_focus: rgb(0x78B4E5).into(),
            text_primary: rgb(0xF3ECE3).into(),
            text_secondary: rgb(0xC2C6CE).into(),
            text_muted: rgb(0x9FA6B3).into(),
            accent: rgb(0x78B4E5).into(),
            on_accent: rgb(0x141A20).into(),
            accent_soft: rgb(0x263748).into(),
            status_running: rgb(0x78B4E5).into(),
            brand_peach: rgb(0xEAB0A3).into(),
            brand_mocha: rgb(0xB39583).into(),
            success: rgb(0x77C7A0).into(),
            success_soft: rgba(0x77C7A022).into(),
            warning: rgb(0xE6BA6D).into(),
            warning_soft: rgba(0xE6BA6D22).into(),
            danger: rgb(0xF08B91).into(),
            danger_soft: rgba(0xF08B9122).into(),
            purple: rgb(0xC084FC).into(),
            purple_soft: rgba(0xC084FC22).into(),
            diff_add_bg: rgba(0x16A34A24).into(),
            diff_add_fg: rgb(0x77C7A0).into(),
            diff_del_bg: rgba(0xDC262624).into(),
            diff_del_fg: rgb(0xF08B91).into(),
        }
    }

    /// QioQio Cream (Signature Light): warm paper `#FAF7F2` canvas, `#F1ECE5` sidebar,
    /// `#FFFCF8` card surface, `#FFFDF9` warm elevated, `#22252C` ink text, `#326DA0` Qio Blue accent.
    pub fn qioqio_cream() -> Self {
        let fonts = UiTypography::from_ui_font_size(UI_FONT_SIZE_DEFAULT);
        let controls = ControlMetrics::from_ui_scale(fonts.scale);
        let code_theme = CodeThemePreference::Auto
            .resolve(ResolvedTheme::QioQioCream)
            .palette();
        Self {
            theme: ResolvedTheme::QioQioCream,
            is_dark: false,
            ui_scale: fonts.scale,
            fonts,
            controls,
            optical_text: OpticalTextMetrics::default(),
            code_theme,
            mono_font_family: DEFAULT_MONO_FONT_FALLBACK,
            code_font_size: px(CODE_FONT_SIZE_DEFAULT),
            bg_canvas: rgb(0xFAF7F2).into(),
            bg_sidebar: rgb(0xF1ECE5).into(),
            bg_titlebar: rgb(0xFAF7F2).into(),
            bg_surface: rgb(0xFFFCF8).into(),
            bg_surface_elevated: rgb(0xFFFDF9).into(),
            bg_message_user: rgb(0xEAE5DD).into(),
            bg_row_hover: rgb(0xEAE5DD).into(),
            bg_row_active: rgb(0xE3EDF5).into(),
            bg_code: code_theme.bg,
            bg_code_inline: rgb(0xF0EBE4).into(),
            bg_terminal: rgb(0xF6F2EB).into(),
            border: rgb(0xDCD3C9).into(),
            border_subtle: rgb(0xE9E2D9).into(),
            border_focus: rgb(0x326DA0).into(),
            text_primary: rgb(0x22252C).into(),
            text_secondary: rgb(0x545B65).into(),
            text_muted: rgb(0x636A73).into(),
            accent: rgb(0x326DA0).into(),
            on_accent: rgb(0xFFFFFF).into(),
            accent_soft: rgb(0xE3EDF5).into(),
            status_running: rgb(0x326DA0).into(),
            brand_peach: rgb(0xF1B1A4).into(),
            brand_mocha: rgb(0x805D50).into(),
            success: rgb(0x26734F).into(),
            success_soft: rgba(0x26734F1A).into(),
            warning: rgb(0x8B5B12).into(),
            warning_soft: rgba(0x8B5B121A).into(),
            danger: rgb(0xB33E45).into(),
            danger_soft: rgba(0xB33E451A).into(),
            purple: rgb(0x7E22CE).into(),
            purple_soft: rgba(0x7E22CE1A).into(),
            diff_add_bg: rgba(0x26734F18).into(),
            diff_add_fg: rgb(0x26734F).into(),
            diff_del_bg: rgba(0xB33E4518).into(),
            diff_del_fg: rgb(0xB33E45).into(),
        }
    }

    /// Classic Light: `#FFFFFF` crisp canvas, `#F5F5F5` sidebar, `#202124` text, `#26282C` graphite accent.
    pub fn classic_light() -> Self {
        let fonts = UiTypography::from_ui_font_size(UI_FONT_SIZE_DEFAULT);
        let controls = ControlMetrics::from_ui_scale(fonts.scale);
        let code_theme = CodeThemePreference::Auto
            .resolve(ResolvedTheme::Light)
            .palette();
        Self {
            theme: ResolvedTheme::Light,
            is_dark: false,
            ui_scale: fonts.scale,
            fonts,
            controls,
            optical_text: OpticalTextMetrics::default(),
            code_theme,
            mono_font_family: DEFAULT_MONO_FONT_FALLBACK,
            code_font_size: px(CODE_FONT_SIZE_DEFAULT),
            bg_canvas: rgb(0xFFFFFF).into(),
            bg_sidebar: rgb(0xF5F5F5).into(),
            bg_titlebar: rgb(0xFFFFFF).into(),
            bg_surface: rgb(0xFFFFFF).into(),
            bg_surface_elevated: rgb(0xFFFFFF).into(),
            bg_message_user: rgb(0xEBECEE).into(),
            bg_row_hover: rgb(0xEDEFF2).into(),
            bg_row_active: rgb(0xDFE3E9).into(),
            bg_code: code_theme.bg,
            bg_code_inline: rgb(0xF3F4F5).into(),
            bg_terminal: rgb(0xF8F9FA).into(),
            border: rgb(0xDADCE0).into(),
            border_subtle: rgb(0xECEEEF).into(),
            border_focus: rgb(0x26282C).into(),
            text_primary: rgb(0x202124).into(),
            text_secondary: rgb(0x4B5058).into(),
            text_muted: rgb(0x5E6670).into(),
            accent: rgb(0x26282C).into(),
            on_accent: rgb(0xFFFFFF).into(),
            accent_soft: rgb(0xE7E8EA).into(),
            status_running: rgb(0x326DA0).into(),
            brand_peach: rgb(0xF1B1A4).into(),
            brand_mocha: rgb(0x805D50).into(),
            success: rgb(0x26734F).into(),
            success_soft: rgba(0x26734F1A).into(),
            warning: rgb(0x8B5B12).into(),
            warning_soft: rgba(0x8B5B121A).into(),
            danger: rgb(0xB33E45).into(),
            danger_soft: rgba(0xB33E451A).into(),
            purple: rgb(0x7E22CE).into(),
            purple_soft: rgba(0x7E22CE1A).into(),
            diff_add_bg: rgba(0x26734F18).into(),
            diff_add_fg: rgb(0x26734F).into(),
            diff_del_bg: rgba(0xB33E4518).into(),
            diff_del_fg: rgb(0xB33E45).into(),
        }
    }

    /// Classic Night: `#08090A` canvas, `#101112` sidebar, `#151617` surface, `#202123` elevated, `#E4E5E8` silver accent.
    pub fn classic_night() -> Self {
        let fonts = UiTypography::from_ui_font_size(UI_FONT_SIZE_DEFAULT);
        let controls = ControlMetrics::from_ui_scale(fonts.scale);
        let code_theme = CodeThemePreference::Auto
            .resolve(ResolvedTheme::Night)
            .palette();
        Self {
            theme: ResolvedTheme::Night,
            is_dark: true,
            ui_scale: fonts.scale,
            fonts,
            controls,
            optical_text: OpticalTextMetrics::default(),
            code_theme,
            mono_font_family: DEFAULT_MONO_FONT_FALLBACK,
            code_font_size: px(CODE_FONT_SIZE_DEFAULT),
            bg_canvas: rgb(0x08090A).into(),
            bg_sidebar: rgb(0x101112).into(),
            bg_titlebar: rgb(0x08090A).into(),
            bg_surface: rgb(0x151617).into(),
            bg_surface_elevated: rgb(0x202123).into(),
            bg_message_user: rgb(0x202123).into(),
            bg_row_hover: rgb(0x1B1C1F).into(),
            bg_row_active: rgb(0x2A2C31).into(),
            bg_code: code_theme.bg,
            bg_code_inline: rgb(0x1D1E22).into(),
            bg_terminal: rgb(0x0E0F11).into(),
            border: rgb(0x353638).into(),
            border_subtle: rgb(0x242527).into(),
            border_focus: rgb(0xE4E5E8).into(),
            text_primary: rgb(0xF1F1F1).into(),
            text_secondary: rgb(0xB8BAC0).into(),
            text_muted: rgb(0x8E929B).into(),
            accent: rgb(0xE4E5E8).into(),
            on_accent: rgb(0x101112).into(),
            accent_soft: rgb(0x26272A).into(),
            status_running: rgb(0x86B7E7).into(),
            brand_peach: rgb(0xEAB0A3).into(),
            brand_mocha: rgb(0xB39583).into(),
            success: rgb(0x77C7A0).into(),
            success_soft: rgba(0x77C7A022).into(),
            warning: rgb(0xE6BA6D).into(),
            warning_soft: rgba(0xE6BA6D22).into(),
            danger: rgb(0xF08B91).into(),
            danger_soft: rgba(0xF08B9122).into(),
            purple: rgb(0xC084FC).into(),
            purple_soft: rgba(0xC084FC22).into(),
            diff_add_bg: rgba(0x16A34A24).into(),
            diff_add_fg: rgb(0x77C7A0).into(),
            diff_del_bg: rgba(0xDC262624).into(),
            diff_del_fg: rgb(0xF08B91).into(),
        }
    }

    pub fn dark() -> Self {
        Self::qioqio_midnight()
    }

    pub fn light() -> Self {
        Self::qioqio_cream()
    }

    /// Neutral overlay: nested actions may sit on a hovered row, a selected
    /// row or an elevated surface. A fixed fill can equal any of those.
    pub fn action_hover(&self) -> Hsla {
        self.text_primary.opacity(if self.is_dark { 0.11 } else { 0.14 })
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

    /// Sidebar session list dot color for active/attention/error sessions.
    /// Ordinary history sessions (`Idle`, `Completed`) show only relative timestamps (no dot).
    /// Dedicated amber-orange for "waiting for you"; other warnings keep their existing color.
    #[must_use]
    pub fn session_waiting_accent(&self) -> Hsla {
        rgb(if self.is_dark { 0xF5AA54 } else { 0xA84B13 }).into()
    }

    #[must_use]
    pub fn room_teal_accent(&self) -> Hsla {
        rgb(if self.is_dark { 0x5EEAD4 } else { 0x0F766E }).into()
    }

    #[must_use]
    pub fn session_dot_color(&self, status: SessionStatus) -> Option<Hsla> {
        match status {
            SessionStatus::Thinking
            | SessionStatus::Streaming
            | SessionStatus::RunningTools => Some(self.status_running),
            SessionStatus::PendingApproval
            | SessionStatus::WaitingUserInput
            | SessionStatus::PlanReview => Some(self.warning),
            SessionStatus::Error => Some(self.danger),
            SessionStatus::Idle | SessionStatus::Completed => None,
        }
    }

    pub fn syntax_color(&self, scope: TokenScope) -> Hsla {
        self.code_theme.color(scope)
    }

    fn terminal_color_raw(&self, color: TerminalColor) -> Hsla {
        match color {
            TerminalColor::DefaultFg => self.text_primary,
            TerminalColor::DefaultBg => self.bg_terminal,
            TerminalColor::Rgb(r, g, b) => {
                let hex = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                rgb(hex).into()
            }
            TerminalColor::Ansi(idx) => rgb(ansi_index_rgb_for_theme(idx, self.is_dark)).into(),
        }
    }

    pub fn terminal_fg(&self, color: TerminalColor) -> Hsla {
        self.terminal_color_raw(color)
    }

    /// Resolves `(fg, optional_bg)` for a terminal cell span, preserving Powerline pill
    /// backgrounds & separator triangles while ensuring un-backgrounded text remains crisp on Light/Cream.
    #[must_use]
    pub fn terminal_cell_colors(
        &self,
        fg: TerminalColor,
        bg: TerminalColor,
        is_powerline: bool,
    ) -> (Hsla, Option<Hsla>) {
        let bg_opt = (bg != TerminalColor::DefaultBg).then(|| self.terminal_color_raw(bg));
        if let Some(bg_hsla) = bg_opt {
            let fg_hsla = if fg == TerminalColor::DefaultFg {
                if bg_hsla.l < 0.55 {
                    rgb(0xF8FAFC).into()
                } else {
                    self.text_primary
                }
            } else {
                self.terminal_color_raw(fg)
            };
            return (fg_hsla, Some(bg_hsla));
        }

        if !self.is_dark && !is_powerline {
            let fg_hsla = match fg {
                TerminalColor::DefaultFg | TerminalColor::Ansi(15) => self.text_primary,
                TerminalColor::Ansi(7) => rgb(0x374151).into(),
                TerminalColor::Ansi(idx @ 248..=255) => {
                    let inv = 232 + (255 - idx);
                    rgb(ansi_index_rgb(inv)).into()
                }
                TerminalColor::Ansi(idx @ 16..=231) => {
                    let mut c: Hsla = rgb(ansi_index_rgb(idx)).into();
                    if c.l > 0.72 {
                        c.l = 0.42;
                    }
                    c
                }
                TerminalColor::Rgb(r, g, b) => {
                    let mut c = self.terminal_color_raw(TerminalColor::Rgb(r, g, b));
                    if c.l > 0.72 {
                        c.l = 0.42;
                    }
                    c
                }
                other => self.terminal_color_raw(other),
            };
            return (fg_hsla, None);
        }

        (self.terminal_color_raw(fg), None)
    }
}

fn ansi_index_rgb_for_theme(idx: u8, is_dark: bool) -> u32 {
    if is_dark || idx >= 16 {
        return ansi_index_rgb(idx);
    }
    match idx {
        0 => 0x24292e,
        1 => 0xdc2626,
        2 => 0x16a34a,
        3 => 0xca8a04,
        4 => 0x2563eb,
        5 => 0x9333ea,
        6 => 0x0891b2,
        7 => 0xe5e7eb,
        8 => 0x6b7280,
        9 => 0xef4444,
        10 => 0x22c55e,
        11 => 0xeab308,
        12 => 0x3b82f6,
        13 => 0xa855f7,
        14 => 0x06b6d4,
        15 => 0xf3f4f6,
        _ => ansi_index_rgb(idx),
    }
}

fn ansi_index_rgb(idx: u8) -> u32 {
    match idx {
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
        16..=231 => {
            const LEVELS: [u32; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
            let n = (idx - 16) as usize;
            let r = LEVELS[n / 36];
            let g = LEVELS[(n / 6) % 6];
            let b = LEVELS[n % 6];
            (r << 16) | (g << 8) | b
        }
        232..=255 => {
            let v = 8 + (idx - 232) as u32 * 10;
            (v << 16) | (v << 8) | v
        }
    }
}

#[cfg(test)]
fn ansi_index_color(idx: u8) -> Hsla {
    rgb(ansi_index_rgb(idx)).into()
}

/// Updates `gpui-kit`'s global `Theme` font sizes to match the configured UI font size.
pub fn apply_ui_font_size(font_size_ui: f32, cx: &mut App) {
    let fonts = UiTypography::from_ui_font_size(font_size_ui);
    Theme::update(cx, |theme| {
        theme.font_size = fonts.body;
        theme.mono_font_size = fonts.code;
    });
}

/// Synchronizes UI font size, monospace code font size & family, and resolved UI font family.
pub fn apply_typography_to_gpui_theme(
    font_size_ui: f32,
    font_size_code: f32,
    mono_family: &'static str,
    resolved_ui: &super::typography::ResolvedUiTypography,
    cx: &mut App,
) {
    let fonts = UiTypography::from_ui_font_size(font_size_ui);
    let clamped_code = if font_size_code.is_finite() {
        font_size_code.clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX)
    } else {
        CODE_FONT_SIZE_DEFAULT
    };
    let primary_ui: gpui_kit::SharedString = resolved_ui.primary_family.clone().into();
    Theme::update(cx, |theme| {
        theme.font_size = fonts.body;
        theme.mono_font_size = px((clamped_code * 2.0).round() / 2.0);
        theme.mono_font_family = mono_family.into();
        theme.font_family = primary_ui;
    });
}

/// Computes the GPUI `window.set_rem_size(...)` value for `font_size_ui`:
/// anchored at standard `16.0px` at default `16.0px` so Tailwind spacing stays balanced across
/// `14 / 16 / 18 / 20`, scaling gently as the user steps font size up or down.
#[must_use]
pub fn rem_size_for_ui_font(font_size_ui: f32) -> Pixels {
    let fonts = UiTypography::from_ui_font_size(font_size_ui);
    let gentle_rem = (16.0 * (1.0 + (fonts.base_px - UI_FONT_SIZE_DEFAULT) / UI_FONT_SIZE_DEFAULT * 0.5))
        .clamp(14.5, 19.0);
    px((gentle_rem * 2.0).round() / 2.0)
}

/// Synchronizes `gpui-kit 1.2.0`'s native global `Theme` tokens with the active resolved theme
/// (`QioQioCream`, `QioQioMidnight`, `Light`, or `Night`).
pub fn apply_desktop_theme(mode: ThemePreference, cx: &mut App) {
    apply_desktop_theme_resolved(mode.resolve(false), cx);
}

pub fn apply_desktop_theme_resolved(resolved: ResolvedTheme, cx: &mut App) {
    let p = DesktopPalette::for_resolved(resolved);
    let gpui_mode = if p.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(gpui_mode, None, cx);

    let (
        primary_hover,
        primary_active,
        secondary_bg,
        secondary_hover,
        secondary_active,
        switch_off,
        danger_bg,
        danger_hover,
        danger_fg,
        solid_danger_hover,
        solid_danger_active,
        on_danger,
    ) = match resolved {
        ResolvedTheme::QioQioMidnight => (
            rgb(0x8DC0EA).into(),
            rgb(0x62A3DA).into(),
            rgb(0x323844).into(),
            rgb(0x3B4352).into(),
            rgb(0x444D5E).into(),
            rgb(0x323842).into(),
            rgba(0xF08B9124).into(),
            rgba(0xF08B9136).into(),
            rgb(0xF08B91).into(),
            rgb(0xE67A81).into(),
            rgb(0xD96970).into(),
            rgb(0x141A20).into(),
        ),
        ResolvedTheme::Night => (
            rgb(0xF2F3F5).into(),
            rgb(0xCFD1D5).into(),
            rgb(0x292C31).into(),
            rgb(0x32363C).into(),
            rgb(0x3B4048).into(),
            rgb(0x303237).into(),
            rgba(0xF08B9124).into(),
            rgba(0xF08B9136).into(),
            rgb(0xF08B91).into(),
            rgb(0xE67A81).into(),
            rgb(0xD96970).into(),
            rgb(0x141A20).into(),
        ),
        ResolvedTheme::QioQioCream => (
            rgb(0x2B5F8D).into(),
            rgb(0x25537B).into(),
            rgb(0xEFEAE2).into(),
            rgb(0xE6E0D6).into(),
            rgb(0xDDD5C9).into(),
            rgb(0xC8BFB3).into(),
            rgba(0xB33E4524).into(),
            rgba(0xB33E4534).into(),
            rgb(0x9E262E).into(),
            rgb(0x9E353B).into(),
            rgb(0x8A2C32).into(),
            rgb(0xFFFFFF).into(),
        ),
        ResolvedTheme::Light => (
            rgb(0x373A40).into(),
            rgb(0x1D1E22).into(),
            rgb(0xF0F1F3).into(),
            rgb(0xE5E7EB).into(),
            rgb(0xDBDDE2).into(),
            rgb(0xC8CCD4).into(),
            rgba(0xB33E4524).into(),
            rgba(0xB33E4534).into(),
            rgb(0x9E262E).into(),
            rgb(0x9E353B).into(),
            rgb(0x8A2C32).into(),
            rgb(0xFFFFFF).into(),
        ),
    };
    let switch_thumb: Hsla = if p.is_dark {
        rgb(0xCBD2DC).into()
    } else {
        rgb(0xFFFFFF).into()
    };
    Theme::update(cx, |theme| {
        theme.radius = p.controls.radius_md;
        theme.window_radius = px(10.0);
        theme.shadow = false;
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
        theme.colors.caret = p.accent;
        theme.colors.selection = p.accent_soft;
        theme.colors.title_bar = p.bg_titlebar;
        theme.colors.title_bar_border = p.border_subtle;
        theme.colors.group_box = p.bg_surface;
        theme.colors.overlay = p.modal_scrim();
        theme.colors.group_box_foreground = p.text_primary;
        theme.colors.popover = p.bg_surface_elevated;
        theme.colors.popover_foreground = p.text_primary;
        theme.colors.muted = p.bg_surface;
        theme.colors.muted_foreground = p.text_muted;
        theme.colors.accent = p.bg_row_hover;
        theme.colors.accent_foreground = p.text_primary;
        theme.colors.secondary = secondary_bg;
        theme.colors.secondary_hover = secondary_hover;
        theme.colors.secondary_active = secondary_active;
        theme.colors.secondary_foreground = p.text_primary;
        theme.colors.button = p.bg_surface;
        theme.colors.button_hover = p.bg_row_hover;
        theme.colors.button_active = p.bg_row_active;
        theme.colors.button_foreground = p.text_primary;
        theme.colors.button_secondary = secondary_bg;
        theme.colors.button_secondary_hover = secondary_hover;
        theme.colors.button_secondary_active = secondary_active;
        theme.colors.button_secondary_foreground = p.text_primary;
        theme.colors.primary = p.accent;
        theme.colors.primary_hover = primary_hover;
        theme.colors.primary_active = primary_active;
        theme.colors.primary_foreground = p.on_accent;
        theme.colors.button_primary = p.accent;
        theme.colors.button_primary_hover = primary_hover;
        theme.colors.button_primary_active = primary_active;
        theme.colors.button_primary_foreground = p.on_accent;
        theme.colors.list = p.bg_surface_elevated;
        theme.colors.list_hover = if p.is_dark {
            secondary_bg
        } else {
            p.bg_row_hover
        };
        theme.colors.list_active = p.bg_row_active;
        theme.colors.list_active_border = p.border_subtle;
        theme.colors.switch = switch_off;
        theme.colors.switch_thumb = switch_thumb;
        theme.colors.tab_bar = p.bg_surface;
        theme.colors.tab_bar_segmented = p.bg_row_hover;
        theme.colors.tab = p.bg_surface;
        theme.colors.tab_active = p.bg_surface_elevated;
        theme.colors.tab_foreground = p.text_secondary;
        theme.colors.tab_active_foreground = p.text_primary;
        theme.colors.progress_bar = p.accent;
        theme.colors.ring = p.accent;
        theme.colors.success = p.success;
        theme.colors.warning = p.warning;
        theme.colors.danger = p.danger;
        theme.colors.danger_hover = solid_danger_hover;
        theme.colors.danger_active = solid_danger_active;
        theme.colors.danger_foreground = on_danger;
        theme.colors.button_danger = danger_bg;
        theme.colors.button_danger_hover = danger_hover;
        theme.colors.button_danger_active = danger_hover;
        theme.colors.button_danger_foreground = danger_fg;
        theme.colors.info = p.accent;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_typography_scales_monotonically_across_14_16_18_20() {
        let t14 = UiTypography::from_ui_font_size(14.0);
        let t16 = UiTypography::from_ui_font_size(16.0);
        let t18 = UiTypography::from_ui_font_size(18.0);
        let t20 = UiTypography::from_ui_font_size(20.0);

        for (a, b) in [(t14, t16), (t16, t18), (t18, t20)] {
            assert!(f32::from(b.micro) > f32::from(a.micro));
            assert!(f32::from(b.xs) > f32::from(a.xs));
            assert!(f32::from(b.sm) > f32::from(a.sm));
            assert!(f32::from(b.body) > f32::from(a.body));
            assert!(f32::from(b.lg) > f32::from(a.lg));
            assert!(f32::from(b.hero) > f32::from(a.hero));
            assert!(f32::from(b.code) > f32::from(a.code));
        }
        assert_eq!(f32::from(t16.body), 16.0);
        assert_eq!(f32::from(rem_size_for_ui_font(16.0)), 16.0);
    }

    #[test]
    fn editorial_prose_and_inline_code_tokens_stay_balanced_across_themes() {
        for theme in [
            ResolvedTheme::Light,
            ResolvedTheme::Night,
            ResolvedTheme::QioQioCream,
            ResolvedTheme::QioQioMidnight,
        ] {
            let p = DesktopPalette::for_resolved(theme);
            assert!(
                f32::from(p.inline_code_font_size(px(18.0))) < 15.0,
                "inline code at 18px prose should step down optically"
            );
            assert!(
                f32::from(p.inline_code_font_size(px(16.0)))
                    < f32::from(p.inline_code_font_size(px(18.0)))
            );
            assert_ne!(p.inline_code_fg(), p.text_primary);
            assert_ne!(p.prose_body_fg(), p.text_primary);
            if p.is_dark {
                assert!(p.prose_body_fg().l > 0.78);
                assert!(p.inline_code_fg().l > 0.70);
                assert!(p.inline_code_bg().l < 0.25);
            } else {
                assert!(p.prose_body_fg().l < 0.25);
                assert!(p.inline_code_fg().l < 0.35);
                assert!(p.inline_code_bg().l > 0.90);
            }
        }
    }

    #[test]
    fn session_dot_color_uses_blue_for_running_across_all_themes() {
        for theme in [
            ResolvedTheme::Light,
            ResolvedTheme::Night,
            ResolvedTheme::QioQioCream,
            ResolvedTheme::QioQioMidnight,
        ] {
            let p = DesktopPalette::for_resolved(theme);
            let run = p
                .session_dot_color(SessionStatus::Streaming)
                .expect("running status dot color");
            // Hue for #326DA0 / #78B4E5 / #86B7E7 sits around ~207deg..210deg (~0.57..0.59) and has chroma > 0.2.
            assert!(run.s > 0.25, "expected non-grayscale blue in {theme:?}");
            assert!(
                (0.50..=0.66).contains(&run.h),
                "expected blue hue in {theme:?}, got {}",
                run.h
            );
            assert_eq!(
                p.session_dot_color(SessionStatus::Thinking),
                Some(p.status_running)
            );
            assert_eq!(
                p.session_dot_color(SessionStatus::RunningTools),
                Some(p.status_running)
            );
            assert_eq!(
                p.session_dot_color(SessionStatus::PendingApproval),
                Some(p.warning)
            );
            assert_eq!(
                p.session_dot_color(SessionStatus::WaitingUserInput),
                Some(p.warning)
            );
            assert_eq!(
                p.session_dot_color(SessionStatus::PlanReview),
                Some(p.warning)
            );
            assert_eq!(p.session_dot_color(SessionStatus::Error), Some(p.danger));
            assert_eq!(p.session_dot_color(SessionStatus::Idle), None);
            assert_eq!(p.session_dot_color(SessionStatus::Completed), None);
        }
    }

    #[test]
    fn xterm_256_color_palette_maps_cube_and_grayscale_distinctly() {
        assert_eq!(ansi_index_rgb(0), 0x18181b);
        assert_eq!(ansi_index_rgb(15), 0xffffff);
        assert_eq!(ansi_index_rgb(16), 0x000000);
        assert_eq!(ansi_index_rgb(21), 0x0000ff);
        assert_eq!(ansi_index_rgb(31), 0x0087af);
        assert_eq!(ansi_index_rgb(196), 0xff0000);
        assert_eq!(ansi_index_rgb(231), 0xffffff);
        assert_eq!(ansi_index_rgb(232), 0x080808);
        assert_eq!(ansi_index_rgb(238), 0x444444);
        assert_eq!(ansi_index_rgb(254), 0xe4e4e4);
        assert_eq!(ansi_index_rgb(255), 0xeeeeee);
        assert_ne!(ansi_index_color(31), ansi_index_color(254));
    }

    #[test]
    fn terminal_theme_colors_adapt_to_light_cream_and_dark_palettes() {
        for theme in [ResolvedTheme::Light, ResolvedTheme::QioQioCream] {
            let p = DesktopPalette::for_resolved(theme);
            assert!(p.bg_terminal.l > 0.90, "{theme:?} terminal bg must be light");
            let (default_fg, bg) =
                p.terminal_cell_colors(TerminalColor::DefaultFg, TerminalColor::DefaultBg, false);
            assert!(bg.is_none());
            assert!(default_fg.l < 0.25, "{theme:?} default fg must be dark");

            let (bright_on_default, _) =
                p.terminal_cell_colors(TerminalColor::Ansi(15), TerminalColor::DefaultBg, false);
            assert!(bright_on_default.l < 0.35);

            let (gray_on_default, _) =
                p.terminal_cell_colors(TerminalColor::Ansi(254), TerminalColor::DefaultBg, false);
            assert!(gray_on_default.l < 0.35);

            // Colored Powerlevel10k pill keeps explicit colored bg and high-contrast light fg
            let (pill_fg, pill_bg) =
                p.terminal_cell_colors(TerminalColor::Ansi(254), TerminalColor::Ansi(31), false);
            assert!(pill_bg.is_some());
            assert!(pill_fg.l > 0.80);

            // Powerline separator glyph preserves exact color without darkening
            let (sep_fg, _) =
                p.terminal_cell_colors(TerminalColor::Ansi(3), TerminalColor::DefaultBg, true);
            assert_eq!(sep_fg, p.terminal_fg(TerminalColor::Ansi(3)));
        }

        for theme in [ResolvedTheme::Night, ResolvedTheme::QioQioMidnight] {
            let p = DesktopPalette::for_resolved(theme);
            assert!(p.bg_terminal.l < 0.15, "{theme:?} terminal bg must be dark");
            let (default_fg, _) =
                p.terminal_cell_colors(TerminalColor::DefaultFg, TerminalColor::DefaultBg, false);
            assert!(default_fg.l > 0.85, "{theme:?} default fg must be light");
        }
    }

    #[test]
    fn optical_text_offset_distinguishes_latin_and_cjk_lines() {
        assert!(!text_contains_cjk("Sonnet 4.5"));
        assert!(!text_contains_cjk("QioQio"));
        assert!(!text_contains_cjk("0.9s"));
        assert!(!text_contains_cjk("qioqio-harness"));
        assert!(text_contains_cjk("思考 0.2s"));
        assert!(text_contains_cjk("执行前确认"));
        assert!(text_contains_cjk("隔离 Worktree"));
        assert!(text_contains_cjk("高"));

        let p = DesktopPalette::qioqio_cream().with_optical_text_metrics(OpticalTextMetrics {
            latin_offset_em: 0.0,
            cjk_offset_em: 0.091,
        });
        assert_eq!(p.text_optical_y_offset("Sonnet 4.5", px(13.5)), px(0.0));
        assert_eq!(p.text_optical_y_offset("QioQio", px(15.0)), px(0.0));
        let cjk_13 = f32::from(p.text_optical_y_offset("思考 0.2s", px(13.0)));
        let cjk_17 = f32::from(p.text_optical_y_offset("隔离 Worktree", px(17.0)));
        assert!(cjk_13 > 1.0 && cjk_13 < 1.4, "got {cjk_13}");
        assert!(cjk_17 > cjk_13, "offset should scale with font size");
    }
}
