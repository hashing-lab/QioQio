use std::collections::HashSet;

use gpui_kit::FontFallbacks;
use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, tr};

/// Recommended Latin UI fonts shown at the top of the searchable Font Picker when installed.
pub const LATIN_RECOMMENDED_CANDIDATES: &[&str] = &[
    "Inter",
    "SF Pro",
    "SF Pro Text",
    "Segoe UI Variable",
    "Segoe UI",
    "Noto Sans",
    "Source Sans 3",
    "Geist Sans",
    "IBM Plex Sans",
    "Adwaita Sans",
    "Ubuntu Sans",
    "Cantarell",
];

/// Recommended Simplified Chinese UI fonts shown at the top of the CJK Font Picker when installed.
pub const CJK_RECOMMENDED_CANDIDATES: &[&str] = &[
    "PingFang SC",
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Noto Sans SC",
    "Noto Sans CJK SC",
    "Source Han Sans SC",
    "HarmonyOS Sans SC",
    "MiSans",
];

pub(super) const KNOWN_CJK_FAMILIES: &[&str] = &[
    "PingFang SC",
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Noto Sans SC",
    "Noto Sans CJK SC",
    "Noto Serif CJK SC",
    "Source Han Sans SC",
    "Source Han Serif SC",
    "HarmonyOS Sans SC",
    "MiSans",
    "WenQuanYi Micro Hei",
    "WenQuanYi Zen Hei",
    "Sarasa Gothic SC",
    "Droid Sans Fallback",
    "SimHei",
    "SimSun",
    "Hiragino Sans GB",
];

const EMOJI_FALLBACK_CANDIDATES: &[&str] = &[
    "Apple Color Emoji",
    "Segoe UI Emoji",
    "Noto Color Emoji",
];

/// Host OS classification for platform-specific UI typography defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFontPlatform {
    MacOs,
    Windows11,
    Windows10,
    Linux,
}

impl HostFontPlatform {
    /// Detects the active host platform, distinguishing Windows 11 vs Windows 10
    /// by checking whether `Segoe UI Variable` is installed.
    #[must_use]
    pub fn current(installed: &[String]) -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            if find_installed_ci(installed, "Segoe UI Variable").is_some() {
                Self::Windows11
            } else {
                Self::Windows10
            }
        } else {
            Self::Linux
        }
    }
}

/// UI typography resolution strategy persisted in `DesktopConfig`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFontMode {
    Auto,
    System,
    Unified,
    #[default]
    Custom,
}

impl UiFontMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::System, Self::Unified, Self::Custom];

    #[must_use]
    pub const fn id_slug(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::System => "system",
            Self::Unified => "unified",
            Self::Custom => "custom",
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Auto => tr(locale, "Auto · Recommended", "自动 · 推荐"),
            Self::System => tr(locale, "Follow System", "跟随系统"),
            Self::Unified => tr(locale, "Cross-Platform Unified", "跨平台统一"),
            Self::Custom => tr(locale, "Custom", "自定义"),
        }
    }
}

/// Independent Latin + Simplified Chinese UI font preferences (persisted in `desktop.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiTypographySettings {
    pub mode: UiFontMode,
    pub latin_font_family: Option<String>,
    pub cjk_font_family: Option<String>,
}

impl UiTypographySettings {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.mode == UiFontMode::Custom
            && self.latin_font_family.is_none()
            && self.cjk_font_family.is_none()
    }
}

/// Which script role a Font Picker is configuring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiFontRole {
    Latin,
    Cjk,
}

/// Result of probing the desktop environment / OS for its active UI font configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemFontProbe {
    pub latin_family: Option<String>,
    pub cjk_family: Option<String>,
    pub source_label: String,
    pub limitation_note: Option<String>,
}

/// Cached snapshot of installed fonts, CJK glyph capability, and OS UI font probe.
#[derive(Clone, Debug, Default)]
pub struct FontInventory {
    pub generation: u64,
    pub installed_families: Vec<String>,
    pub cjk_capable_families: HashSet<String>,
    /// Families whose loaded GPUI faces expose only a single weight (e.g. variable-only TTF/OTF
    /// files on Linux where `CosmicTextSystem` maps `NORMAL` and `BOLD` to the same static face,
    /// collapsing both Latin and CJK fallback headings/bold spans to weight 400).
    pub single_weight_families: HashSet<String>,
    pub system_probe: SystemFontProbe,
}

/// Resolved runtime UI typography applied globally to GPUI `Theme` and root element `TextStyle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedUiTypography {
    pub mode: UiFontMode,
    pub primary_family: String,
    pub latin_display_name: String,
    pub latin_requested: Option<String>,
    pub latin_is_fallback: bool,
    pub cjk_family: Option<String>,
    pub cjk_display_name: String,
    pub cjk_requested: Option<String>,
    pub cjk_is_fallback: bool,
    pub fallback_chain: Vec<String>,
    pub system_source: Option<String>,
    pub limitation_note: Option<String>,
}

impl ResolvedUiTypography {
    #[must_use]
    pub fn gpui_font_fallbacks(&self) -> Option<FontFallbacks> {
        (!self.fallback_chain.is_empty())
            .then(|| FontFallbacks::from_fonts(self.fallback_chain.clone()))
    }
}

/// Partitioned options for the searchable Font Picker popover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontPickerSections {
    pub recommended: Vec<String>,
    pub installed: Vec<String>,
    pub hidden_recommended_count: usize,
}

pub(super) fn find_installed_ci(installed: &[String], name: &str) -> Option<String> {
    let needle = name.trim();
    if needle.is_empty() {
        return None;
    }
    installed
        .iter()
        .find(|f| f.eq_ignore_ascii_case(needle))
        .cloned()
}

pub(super) fn pick_first_installed(installed: &[String], candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find_map(|c| find_installed_ci(installed, c))
}

fn pick_preferred_latin(
    installed: &[String],
    single_weight: &HashSet<String>,
    candidates: &[&str],
) -> Option<String> {
    if let Some(multi_weight) = candidates.iter().find_map(|c| {
        let exact = find_installed_ci(installed, c)?;
        (!single_weight.contains(&exact)).then_some(exact)
    }) {
        return Some(multi_weight);
    }
    pick_first_installed(installed, candidates)
}

pub(super) fn sorted_cjk_families(cjk_capable: &HashSet<String>) -> Vec<String> {
    let mut list: Vec<String> = cjk_capable.iter().cloned().collect();
    list.sort_by_key(|a| a.to_ascii_lowercase());
    list
}

pub(super) fn is_likely_cjk_family(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cjk")
        || lower.contains("sc")
        || lower.contains("pingfang")
        || lower.contains("yahei")
        || lower.contains("source han")
        || lower.contains("harmonyos")
        || lower.contains("misans")
        || lower.contains("wenquanyi")
        || lower.contains("sarasa")
        || lower.contains("noto sans sc")
        || lower.contains("simsun")
        || lower.contains("simhei")
}

pub(super) fn platform_latin_chain(platform: HostFontPlatform) -> &'static [&'static str] {
    match platform {
        HostFontPlatform::MacOs => &[
            "SF Pro",
            "SF Pro Text",
            "Helvetica Neue",
            "Noto Sans",
            "DejaVu Sans",
        ],
        HostFontPlatform::Windows11 => &["Segoe UI Variable", "Segoe UI", "Noto Sans", "Arial"],
        HostFontPlatform::Windows10 => &["Segoe UI", "Noto Sans", "Arial"],
        HostFontPlatform::Linux => &[
            "Inter",
            "Source Sans 3",
            "Noto Sans",
            "IBM Plex Sans",
            "Ubuntu Sans",
            "Adwaita Sans",
            "Cantarell",
            "Liberation Sans",
            "DejaVu Sans",
            "Droid Sans",
        ],
    }
}

fn platform_cjk_chain(platform: HostFontPlatform) -> &'static [&'static str] {
    match platform {
        HostFontPlatform::MacOs => &[
            "PingFang SC",
            "Noto Sans SC",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "Hiragino Sans GB",
        ],
        HostFontPlatform::Windows11 | HostFontPlatform::Windows10 => &[
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "Noto Sans SC",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
        ],
        HostFontPlatform::Linux => &[
            "Noto Sans CJK SC",
            "Noto Sans SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
            "Droid Sans",
        ],
    }
}

fn resolve_auto_latin(
    platform: HostFontPlatform,
    inventory: &FontInventory,
) -> (String, String, bool) {
    let installed = &inventory.installed_families;
    match platform {
        HostFontPlatform::MacOs => {
            if let Some(exact) = find_installed_ci(installed, "SF Pro")
                .or_else(|| find_installed_ci(installed, "SF Pro Text"))
            {
                return (exact.clone(), exact, false);
            }
            if cfg!(target_os = "macos") || find_installed_ci(installed, ".SystemUIFont").is_some()
            {
                return (".SystemUIFont".to_owned(), "SF Pro".to_owned(), false);
            }
            if let Some(fb) = pick_first_installed(installed, platform_latin_chain(platform)) {
                return (fb.clone(), fb, true);
            }
        }
        HostFontPlatform::Windows11 | HostFontPlatform::Windows10 | HostFontPlatform::Linux => {
            let chain = platform_latin_chain(platform);
            if let Some(first_expected) = chain.first()
                && let Some(exact) = find_installed_ci(installed, first_expected)
                && !inventory.single_weight_families.contains(&exact)
            {
                return (exact.clone(), exact, false);
            }
            if let Some(fb) =
                pick_preferred_latin(installed, &inventory.single_weight_families, chain)
            {
                return (fb.clone(), fb, true);
            }
        }
    }
    if let Some(sys) = inventory.system_probe.latin_family.clone() {
        return (sys.clone(), sys, true);
    }
    if let Some(first) = installed.first().cloned() {
        return (first.clone(), first, true);
    }
    (".SystemUIFont".to_owned(), "System Sans".to_owned(), true)
}

fn resolve_auto_cjk(
    platform: HostFontPlatform,
    inventory: &FontInventory,
) -> (Option<String>, String, bool) {
    let installed = &inventory.installed_families;
    let chain = platform_cjk_chain(platform);
    if let Some(first_expected) = chain.first()
        && let Some(exact) = find_installed_ci(installed, first_expected)
    {
        return (Some(exact.clone()), exact, false);
    }
    if let Some(fb) = pick_first_installed(installed, chain) {
        return (Some(fb.clone()), fb, true);
    }
    if let Some(sys_cjk) = inventory.system_probe.cjk_family.clone() {
        return (Some(sys_cjk.clone()), sys_cjk, true);
    }
    if let Some(any_cjk) = sorted_cjk_families(&inventory.cjk_capable_families)
        .into_iter()
        .next()
    {
        return (Some(any_cjk.clone()), any_cjk, true);
    }
    (None, "System CJK Fallback".to_owned(), true)
}

/// Resolves active UI typography (primary Latin font + ordered CJK/Emoji fallback chain)
/// from persisted preferences, detected OS platform, and cached font inventory.
#[must_use]
pub fn resolve_ui_typography(
    settings: &UiTypographySettings,
    platform: HostFontPlatform,
    inventory: &FontInventory,
) -> ResolvedUiTypography {
    let installed = &inventory.installed_families;
    let (
        primary_family,
        latin_display_name,
        latin_requested,
        latin_is_fallback,
        cjk_family,
        cjk_display_name,
        cjk_requested,
        cjk_is_fallback,
        system_source,
        limitation_note,
    ) = match settings.mode {
        UiFontMode::Auto => {
            let (lat, lat_disp, lat_fb) = resolve_auto_latin(platform, inventory);
            let (cjk, cjk_disp, cjk_fb) = resolve_auto_cjk(platform, inventory);
            (lat, lat_disp, None, lat_fb, cjk, cjk_disp, None, cjk_fb, None, None)
        }
        UiFontMode::System => {
            let (lat, lat_disp, lat_fb) = match &inventory.system_probe.latin_family {
                Some(fam) => {
                    let disp = if fam == ".SystemUIFont" && platform == HostFontPlatform::MacOs {
                        "SF Pro (System)".to_owned()
                    } else {
                        fam.clone()
                    };
                    (fam.clone(), disp, false)
                }
                None => resolve_auto_latin(platform, inventory),
            };
            let (cjk, cjk_disp, cjk_fb) = match &inventory.system_probe.cjk_family {
                Some(fam) => (Some(fam.clone()), fam.clone(), false),
                None => resolve_auto_cjk(platform, inventory),
            };
            (
                lat,
                lat_disp,
                None,
                lat_fb,
                cjk,
                cjk_disp,
                None,
                cjk_fb,
                Some(inventory.system_probe.source_label.clone()),
                inventory.system_probe.limitation_note.clone(),
            )
        }
        UiFontMode::Unified => {
            let (lat, lat_disp, lat_fb) = match find_installed_ci(installed, "Inter") {
                Some(exact) => (exact.clone(), exact, false),
                None => {
                    let (fb, fb_disp, _) = resolve_auto_latin(platform, inventory);
                    (fb, fb_disp, true)
                }
            };
            let (cjk, cjk_disp, cjk_fb) = match find_installed_ci(installed, "Noto Sans SC") {
                Some(exact) => (Some(exact.clone()), exact, false),
                None => {
                    let (fb, fb_disp, _) = resolve_auto_cjk(platform, inventory);
                    (fb, fb_disp, true)
                }
            };
            (
                lat,
                lat_disp,
                Some("Inter".to_owned()),
                lat_fb,
                cjk,
                cjk_disp,
                Some("Noto Sans SC".to_owned()),
                cjk_fb,
                None,
                None,
            )
        }
        UiFontMode::Custom => {
            let lat_req = settings
                .latin_font_family
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let (lat, lat_disp, lat_fb) = match lat_req.as_deref() {
                Some(req) => match find_installed_ci(installed, req) {
                    Some(exact) => (exact.clone(), exact, false),
                    None => {
                        let (fb, fb_disp, _) = resolve_auto_latin(platform, inventory);
                        (fb, fb_disp, true)
                    }
                },
                None => resolve_auto_latin(platform, inventory),
            };

            let cjk_req = settings
                .cjk_font_family
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let (cjk, cjk_disp, cjk_fb) = match cjk_req.as_deref() {
                Some(req) => match find_installed_ci(installed, req) {
                    Some(exact) => (Some(exact.clone()), exact, false),
                    None => {
                        let (fb, fb_disp, _) = resolve_auto_cjk(platform, inventory);
                        (fb, fb_disp, true)
                    }
                },
                None => resolve_auto_cjk(platform, inventory),
            };
            (
                lat,
                lat_disp,
                lat_req,
                lat_fb,
                cjk,
                cjk_disp,
                cjk_req,
                cjk_fb,
                None,
                None,
            )
        }
    };

    let mut fallback_chain = Vec::new();
    let mut push_fb = |cand: &str| {
        if !cand.eq_ignore_ascii_case(&primary_family)
            && !fallback_chain.iter().any(|f: &String| f.eq_ignore_ascii_case(cand))
        {
            fallback_chain.push(cand.to_owned());
        }
    };
    if let Some(ref cjk) = cjk_family {
        push_fb(cjk);
    }
    for &cjk_cand in platform_cjk_chain(platform) {
        if let Some(exact) = find_installed_ci(installed, cjk_cand) {
            push_fb(&exact);
        }
    }
    for &lat_cand in platform_latin_chain(platform) {
        if let Some(exact) = find_installed_ci(installed, lat_cand) {
            push_fb(&exact);
        }
    }
    for &emoji in EMOJI_FALLBACK_CANDIDATES {
        if let Some(exact) = find_installed_ci(installed, emoji) {
            push_fb(&exact);
        }
    }

    ResolvedUiTypography {
        mode: settings.mode,
        primary_family,
        latin_display_name,
        latin_requested,
        latin_is_fallback,
        cjk_family,
        cjk_display_name,
        cjk_requested,
        cjk_is_fallback,
        fallback_chain,
        system_source,
        limitation_note,
    }
}

/// Partitions installed fonts into Recommended (installed-only) and sorted Installed sections
/// for the searchable Font Picker popover.
#[must_use]
pub fn build_font_picker_sections(
    role: UiFontRole,
    query: &str,
    inventory: &FontInventory,
) -> FontPickerSections {
    let needle = query.trim().to_ascii_lowercase();
    let matches_query =
        |name: &str| needle.is_empty() || name.to_ascii_lowercase().contains(&needle);

    let candidates = match role {
        UiFontRole::Latin => LATIN_RECOMMENDED_CANDIDATES,
        UiFontRole::Cjk => CJK_RECOMMENDED_CANDIDATES,
    };

    let mut recommended = Vec::new();
    let mut rec_lower = HashSet::new();
    let mut hidden_recommended_count = 0usize;
    for &cand in candidates {
        if let Some(exact) = find_installed_ci(&inventory.installed_families, cand) {
            let key = exact.to_ascii_lowercase();
            if rec_lower.insert(key) && matches_query(&exact) {
                recommended.push(exact);
            }
        } else {
            hidden_recommended_count += 1;
        }
    }

    let mut cjk_rest = Vec::new();
    let mut other_rest = Vec::new();
    for fam in &inventory.installed_families {
        if rec_lower.contains(&fam.to_ascii_lowercase()) || !matches_query(fam) {
            continue;
        }
        if role == UiFontRole::Cjk
            && (inventory.cjk_capable_families.contains(fam) || is_likely_cjk_family(fam))
        {
            cjk_rest.push(fam.clone());
        } else {
            other_rest.push(fam.clone());
        }
    }
    cjk_rest.sort_by_key(|a| a.to_ascii_lowercase());
    other_rest.sort_by_key(|a| a.to_ascii_lowercase());
    cjk_rest.extend(other_rest);

    FontPickerSections {
        recommended,
        installed: cjk_rest,
        hidden_recommended_count,
    }
}

#[cfg(test)]
#[path = "typography_tests.rs"]
mod typography_tests;
