use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use gpui_kit::App;

use super::typography::{
    FontInventory, HostFontPlatform, KNOWN_CJK_FAMILIES, ResolvedUiTypography, SystemFontProbe,
    UiTypographySettings, find_installed_ci, is_likely_cjk_family, pick_first_installed,
    platform_latin_chain, resolve_ui_typography, sorted_cjk_families,
};

static FONT_INVENTORY: OnceLock<RwLock<Option<FontInventory>>> = OnceLock::new();
static FONT_INVENTORY_GEN: AtomicU64 = AtomicU64::new(1);

fn inventory_cell() -> &'static RwLock<Option<FontInventory>> {
    FONT_INVENTORY.get_or_init(|| RwLock::new(None))
}

/// Returns the cached system font inventory, initializing it once from GPUI `TextSystem`.
#[must_use]
pub fn cached_font_inventory(cx: &App) -> FontInventory {
    if let Ok(guard) = inventory_cell().read()
        && let Some(inv) = guard.as_ref()
        && !inv.installed_families.is_empty()
    {
        return inv.clone();
    }
    refresh_font_inventory(cx)
}

/// Re-queries GPUI `TextSystem` and OS font probes, advancing the inventory generation.
pub fn refresh_font_inventory(cx: &App) -> FontInventory {
    let inv = build_font_inventory(cx);
    if let Ok(mut guard) = inventory_cell().write() {
        *guard = Some(inv.clone());
    }
    inv
}

/// Returns cached installed font family names from the shared inventory.
#[must_use]
pub fn installed_font_names(cx: &App) -> Vec<String> {
    cached_font_inventory(cx).installed_families
}

/// Resolves active UI typography against the live GPUI `App` font inventory.
#[must_use]
pub fn resolve_ui_typography_live(
    settings: &UiTypographySettings,
    cx: &App,
) -> ResolvedUiTypography {
    let inventory = cached_font_inventory(cx);
    let platform = HostFontPlatform::current(&inventory.installed_families);
    resolve_ui_typography(settings, platform, &inventory)
}

fn build_font_inventory(cx: &App) -> FontInventory {
    let raw_names = cx.text_system().all_font_names();
    let mut seen_lower = HashSet::new();
    let mut installed_families = Vec::with_capacity(raw_names.len());
    for name in raw_names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen_lower.insert(key) {
            installed_families.push(trimmed.to_owned());
        }
    }
    installed_families.sort_by_key(|a| a.to_ascii_lowercase());

    let mut cjk_capable_families = HashSet::new();
    for &known in KNOWN_CJK_FAMILIES {
        if let Some(exact) = find_installed_ci(&installed_families, known) {
            cjk_capable_families.insert(exact);
        }
    }
    if cfg!(target_os = "linux") {
        for fam in probe_linux_fc_cjk_families() {
            if let Some(exact) = find_installed_ci(&installed_families, &fam) {
                cjk_capable_families.insert(exact);
            }
        }
    }

    let mut single_weight_families = HashSet::new();
    if cfg!(target_os = "linux") {
        let text_system = cx.text_system();
        for &cand in platform_latin_chain(HostFontPlatform::Linux) {
            if let Some(exact) = find_installed_ci(&installed_families, cand) {
                let regular = text_system.resolve_font(&gpui_kit::Font {
                    family: exact.clone().into(),
                    weight: gpui_kit::FontWeight::NORMAL,
                    ..Default::default()
                });
                let bold = text_system.resolve_font(&gpui_kit::Font {
                    family: exact.clone().into(),
                    weight: gpui_kit::FontWeight::BOLD,
                    ..Default::default()
                });
                if regular == bold {
                    single_weight_families.insert(exact);
                }
            }
        }
    }

    let system_probe = probe_system_fonts(&installed_families, &cjk_capable_families, cx);
    let generation = FONT_INVENTORY_GEN.fetch_add(1, Ordering::Relaxed);
    FontInventory {
        generation,
        installed_families,
        cjk_capable_families,
        single_weight_families,
        system_probe,
    }
}

fn probe_system_fonts(
    installed: &[String],
    cjk_capable: &HashSet<String>,
    cx: &App,
) -> SystemFontProbe {
    let text_system = cx.text_system();
    let gpui_sys_family = text_system
        .get_font_for_id(text_system.resolve_font(&gpui_kit::font(".SystemUIFont")))
        .map(|f| f.family.to_string())
        .filter(|fam| fam != ".SystemUIFont")
        .and_then(|fam| find_installed_ci(installed, &fam));

    if cfg!(target_os = "macos") {
        let latin = Some(".SystemUIFont".to_owned());
        let cjk = pick_first_installed(
            installed,
            &["PingFang SC", "Noto Sans SC", "Noto Sans CJK SC", "Source Han Sans SC"],
        );
        return SystemFontProbe {
            latin_family: latin,
            cjk_family: cjk,
            source_label: "macOS CoreText (.SystemUIFont)".to_owned(),
            limitation_note: None,
        };
    }

    if cfg!(target_os = "windows") {
        let latin = pick_first_installed(installed, &["Segoe UI Variable", "Segoe UI"])
            .or(gpui_sys_family)
            .or_else(|| Some(".SystemUIFont".to_owned()));
        let cjk = pick_first_installed(
            installed,
            &[
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "Noto Sans SC",
                "Noto Sans CJK SC",
            ],
        );
        return SystemFontProbe {
            latin_family: latin,
            cjk_family: cjk,
            source_label: "Windows DirectWrite".to_owned(),
            limitation_note: None,
        };
    }

    // Linux: try GNOME gsettings -> KDE kdeglobals -> Fontconfig fc-match -> GPUI .SystemUIFont
    let mut source_parts: Vec<&'static str> = Vec::new();
    let mut latin_family = probe_gnome_font(installed)
        .inspect(|_| {
            source_parts.push("GNOME gsettings");
        })
        .or_else(|| {
            probe_kde_font(installed).inspect(|_| {
                source_parts.push("KDE kdeglobals");
            })
        });

    if latin_family.is_none()
        && let Some(fc_lat) = probe_fc_match("sans-serif", installed)
    {
        source_parts.push("Fontconfig");
        latin_family = Some(fc_lat);
    }
    if latin_family.is_none()
        && let Some(gpui_fam) = gpui_sys_family
    {
        source_parts.push("GPUI .SystemUIFont");
        latin_family = Some(gpui_fam);
    }

    let cjk_family = probe_fc_match("sans-serif:lang=zh-cn", installed)
        .filter(|fam| cjk_capable.contains(fam) || is_likely_cjk_family(fam))
        .or_else(|| {
            pick_first_installed(
                installed,
                &[
                    "Noto Sans CJK SC",
                    "Noto Sans SC",
                    "Source Han Sans SC",
                    "WenQuanYi Micro Hei",
                ],
            )
        })
        .or_else(|| sorted_cjk_families(cjk_capable).into_iter().next());

    let limitation_note = if source_parts.is_empty() {
        Some(
            "Desktop environment font settings unavailable; fell back to installed defaults."
                .to_owned(),
        )
    } else if !source_parts.contains(&"GNOME gsettings")
        && !source_parts.contains(&"KDE kdeglobals")
    {
        Some("Using Fontconfig / GPUI system font resolution (no GNOME/KDE override found).".to_owned())
    } else {
        None
    };

    SystemFontProbe {
        latin_family,
        cjk_family,
        source_label: if source_parts.is_empty() {
            "Linux Default Fallback".to_owned()
        } else {
            source_parts.join(" + ")
        },
        limitation_note,
    }
}

fn probe_gnome_font(installed: &[String]) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "font-name"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let parsed = parse_gsettings_font_name(&raw)?;
    find_installed_ci(installed, &parsed)
}

fn probe_kde_font(installed: &[String]) -> Option<String> {
    let config_dir = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")))?;
    let raw = std::fs::read_to_string(config_dir.join("kdeglobals")).ok()?;
    let parsed = parse_kdeglobals_font(&raw)?;
    find_installed_ci(installed, &parsed)
}

fn probe_fc_match(pattern: &str, installed: &[String]) -> Option<String> {
    let out = Command::new("fc-match")
        .args(["-f", "%{family}\n", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    for candidate in raw.lines().flat_map(|line| line.split(',')) {
        let trimmed = candidate.trim();
        if !trimmed.is_empty()
            && let Some(exact) = find_installed_ci(installed, trimmed)
        {
            return Some(exact);
        }
    }
    None
}

fn probe_linux_fc_cjk_families() -> Vec<String> {
    let Ok(out) = Command::new("fc-list")
        .args([":lang=zh-cn", "family"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    raw.lines()
        .flat_map(|l| l.split(','))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parses `gsettings get org.gnome.desktop.interface font-name` output like `'Adwaita Sans 11'`.
#[must_use]
pub fn parse_gsettings_font_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('\'').trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.last().is_some_and(|p| p.parse::<f32>().is_ok()) {
        parts.pop();
    }
    while parts.last().is_some_and(|p| {
        matches!(
            p.to_ascii_lowercase().as_str(),
            "regular" | "medium" | "semibold" | "bold" | "light" | "italic"
        )
    }) {
        if parts.len() <= 1 {
            break;
        }
        parts.pop();
    }
    let joined = parts.join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// Parses KDE `kdeglobals` `[General]` `font=Noto Sans,10,-1,5,400,0,0,0,0,0` first field.
#[must_use]
pub fn parse_kdeglobals_font(raw: &str) -> Option<String> {
    let mut in_general = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_general = trimmed.eq_ignore_ascii_case("[General]");
            continue;
        }
        if in_general
            && let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("font")
        {
            let family = val.split(',').next()?.trim();
            if !family.is_empty() {
                return Some(family.to_owned());
            }
        }
    }
    None
}
