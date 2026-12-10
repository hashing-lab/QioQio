pub mod code_theme;
pub mod font_resolver;
pub mod palette;
pub mod typography;

pub use code_theme::{CodeThemeId, CodeThemePalette, CodeThemePreference};
pub use palette::{
    DesktopPalette, OpticalTextMetrics, UiTypography, apply_desktop_theme,
    apply_desktop_theme_resolved, apply_typography_to_gpui_theme, apply_ui_font_size,
    available_mono_fonts, probe_optical_text_metrics, rem_size_for_ui_font,
    resolve_mono_font_family, text_contains_cjk,
};
pub use font_resolver::{
    cached_font_inventory, installed_font_names, refresh_font_inventory, resolve_ui_typography_live,
};
pub use typography::{
    CJK_RECOMMENDED_CANDIDATES, FontInventory, FontPickerSections, HostFontPlatform,
    LATIN_RECOMMENDED_CANDIDATES, ResolvedUiTypography, SystemFontProbe, UiFontMode, UiFontRole,
    UiTypographySettings, build_font_picker_sections, resolve_ui_typography,
};
