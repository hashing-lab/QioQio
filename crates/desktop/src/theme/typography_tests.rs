use super::*;
use super::super::font_resolver::{parse_gsettings_font_name, parse_kdeglobals_font};

fn make_inventory(families: &[&str], probe: SystemFontProbe) -> FontInventory {
    let installed_families: Vec<String> = families.iter().map(|s| (*s).to_owned()).collect();
    let mut cjk_capable_families = HashSet::new();
    for fam in &installed_families {
        if is_likely_cjk_family(fam) {
            cjk_capable_families.insert(fam.clone());
        }
    }
    FontInventory {
        generation: 1,
        installed_families,
        cjk_capable_families,
        single_weight_families: HashSet::new(),
        system_probe: probe,
    }
}

#[test]
fn auto_resolves_platform_recommendations_and_fallbacks() {
    // macOS full recommendations
    let mac_inv = make_inventory(
        &["SF Pro", "PingFang SC", "Helvetica Neue", "Apple Color Emoji"],
        SystemFontProbe::default(),
    );
    let mac = resolve_ui_typography(
        &UiTypographySettings::default(),
        HostFontPlatform::MacOs,
        &mac_inv,
    );
    assert_eq!(mac.primary_family, "SF Pro");
    assert!(!mac.latin_is_fallback);
    assert_eq!(mac.cjk_family.as_deref(), Some("PingFang SC"));
    assert!(!mac.cjk_is_fallback);
    assert!(mac.fallback_chain.contains(&"PingFang SC".to_owned()));
    assert!(mac.fallback_chain.contains(&"Apple Color Emoji".to_owned()));

    // Windows 11 vs Windows 10 distinction & missing CJK fallback
    let win11_inv = make_inventory(
        &["Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", "Segoe UI Emoji"],
        SystemFontProbe::default(),
    );
    assert_eq!(
        HostFontPlatform::current(&win11_inv.installed_families),
        if cfg!(target_os = "windows") {
            HostFontPlatform::Windows11
        } else if cfg!(target_os = "macos") {
            HostFontPlatform::MacOs
        } else {
            HostFontPlatform::Linux
        }
    );
    let win11 = resolve_ui_typography(
        &UiTypographySettings::default(),
        HostFontPlatform::Windows11,
        &win11_inv,
    );
    assert_eq!(win11.primary_family, "Segoe UI Variable");
    assert_eq!(win11.cjk_family.as_deref(), Some("Microsoft YaHei UI"));
    assert!(!win11.latin_is_fallback);
    assert!(!win11.cjk_is_fallback);

    let win10_fallback_inv = make_inventory(
        &["Segoe UI", "Noto Sans SC"],
        SystemFontProbe::default(),
    );
    let win10 = resolve_ui_typography(
        &UiTypographySettings::default(),
        HostFontPlatform::Windows10,
        &win10_fallback_inv,
    );
    assert_eq!(win10.primary_family, "Segoe UI");
    assert!(!win10.latin_is_fallback);
    assert_eq!(win10.cjk_family.as_deref(), Some("Noto Sans SC"));
    assert!(win10.cjk_is_fallback);

    // Linux fallback when Inter is not installed
    let linux_inv = make_inventory(
        &["Adwaita Sans", "Cantarell", "Noto Sans CJK SC", "Noto Color Emoji"],
        SystemFontProbe::default(),
    );
    let linux = resolve_ui_typography(
        &UiTypographySettings::default(),
        HostFontPlatform::Linux,
        &linux_inv,
    );
    assert_eq!(linux.primary_family, "Adwaita Sans");
    assert!(linux.latin_is_fallback);
    assert_eq!(linux.cjk_family.as_deref(), Some("Noto Sans CJK SC"));
    assert!(!linux.cjk_is_fallback);
    assert_eq!(linux.fallback_chain[0], "Noto Sans CJK SC");
    assert!(linux.fallback_chain.contains(&"Noto Color Emoji".to_owned()));
}

#[test]
fn system_mode_honors_de_probe_and_reports_limitation() {
    let inv = make_inventory(
        &["Ubuntu Sans", "Noto Sans CJK SC"],
        SystemFontProbe {
            latin_family: Some("Ubuntu Sans".to_owned()),
            cjk_family: Some("Noto Sans CJK SC".to_owned()),
            source_label: "GNOME gsettings".to_owned(),
            limitation_note: None,
        },
    );
    let resolved = resolve_ui_typography(
        &UiTypographySettings {
            mode: UiFontMode::System,
            ..Default::default()
        },
        HostFontPlatform::Linux,
        &inv,
    );
    assert_eq!(resolved.primary_family, "Ubuntu Sans");
    assert_eq!(resolved.cjk_family.as_deref(), Some("Noto Sans CJK SC"));
    assert_eq!(resolved.system_source.as_deref(), Some("GNOME gsettings"));
    assert!(resolved.limitation_note.is_none());

    let limited_inv = make_inventory(
        &["DejaVu Sans"],
        SystemFontProbe {
            latin_family: None,
            cjk_family: None,
            source_label: "Linux Default Fallback".to_owned(),
            limitation_note: Some("DE settings unavailable".to_owned()),
        },
    );
    let limited = resolve_ui_typography(
        &UiTypographySettings {
            mode: UiFontMode::System,
            ..Default::default()
        },
        HostFontPlatform::Linux,
        &limited_inv,
    );
    assert_eq!(limited.primary_family, "DejaVu Sans");
    assert_eq!(
        limited.limitation_note.as_deref(),
        Some("DE settings unavailable")
    );
}

#[test]
fn unified_mode_reports_truthful_fallback_when_inter_or_noto_missing() {
    let present_inv = make_inventory(&["Inter", "Noto Sans SC"], SystemFontProbe::default());
    let ok = resolve_ui_typography(
        &UiTypographySettings {
            mode: UiFontMode::Unified,
            ..Default::default()
        },
        HostFontPlatform::Linux,
        &present_inv,
    );
    assert_eq!(ok.primary_family, "Inter");
    assert!(!ok.latin_is_fallback);
    assert_eq!(ok.cjk_family.as_deref(), Some("Noto Sans SC"));
    assert!(!ok.cjk_is_fallback);

    let missing_inv = make_inventory(
        &["Adwaita Sans", "Noto Sans CJK SC"],
        SystemFontProbe::default(),
    );
    let fb = resolve_ui_typography(
        &UiTypographySettings {
            mode: UiFontMode::Unified,
            ..Default::default()
        },
        HostFontPlatform::Linux,
        &missing_inv,
    );
    assert_eq!(fb.primary_family, "Adwaita Sans");
    assert!(fb.latin_is_fallback);
    assert_eq!(fb.latin_requested.as_deref(), Some("Inter"));
    assert_eq!(fb.cjk_family.as_deref(), Some("Noto Sans CJK SC"));
    assert!(fb.cjk_is_fallback);
    assert_eq!(fb.cjk_requested.as_deref(), Some("Noto Sans SC"));
}

#[test]
fn custom_mode_resolves_latin_and_cjk_independently_and_handles_missing_names() {
    let inv = make_inventory(
        &["DejaVu Sans", "Cantarell", "Noto Serif CJK SC", "Noto Sans CJK SC"],
        SystemFontProbe::default(),
    );
    let custom = UiTypographySettings {
        mode: UiFontMode::Custom,
        latin_font_family: Some("dejavu sans".to_owned()),
        cjk_font_family: Some("Noto Serif CJK SC".to_owned()),
    };
    let resolved = resolve_ui_typography(&custom, HostFontPlatform::Linux, &inv);
    assert_eq!(resolved.primary_family, "DejaVu Sans");
    assert!(!resolved.latin_is_fallback);
    assert_eq!(resolved.cjk_family.as_deref(), Some("Noto Serif CJK SC"));
    assert!(!resolved.cjk_is_fallback);
    assert_eq!(resolved.fallback_chain[0], "Noto Serif CJK SC");

    // Invalid font name falls back safely without mutating user setting
    let missing = UiTypographySettings {
        mode: UiFontMode::Custom,
        latin_font_family: Some("NonExistent Font XYZ".to_owned()),
        cjk_font_family: Some("Missing CJK Font".to_owned()),
    };
    let safe = resolve_ui_typography(&missing, HostFontPlatform::Linux, &inv);
    assert_eq!(safe.primary_family, "Cantarell");
    assert!(safe.latin_is_fallback);
    assert_eq!(safe.latin_requested.as_deref(), Some("NonExistent Font XYZ"));
    assert_eq!(safe.cjk_family.as_deref(), Some("Noto Sans CJK SC"));
    assert!(safe.cjk_is_fallback);
    assert_eq!(safe.cjk_requested.as_deref(), Some("Missing CJK Font"));
}

#[test]
fn font_picker_sections_only_show_installed_recommended_and_filter_cleanly() {
    let inv = make_inventory(
        &[
            "Adwaita Sans",
            "Arial",
            "DejaVu Sans",
            "Noto Sans",
            "Noto Sans CJK SC",
            "Noto Serif CJK SC",
            "Ubuntu Sans",
        ],
        SystemFontProbe::default(),
    );
    let latin_all = build_font_picker_sections(UiFontRole::Latin, "", &inv);
    assert_eq!(
        latin_all.recommended,
        vec!["Noto Sans", "Adwaita Sans", "Ubuntu Sans"]
    );
    assert!(!latin_all.recommended.contains(&"SF Pro".to_owned()));
    assert!(latin_all.hidden_recommended_count > 0);
    assert!(latin_all.installed.contains(&"Arial".to_owned()));
    assert!(latin_all.installed.contains(&"DejaVu Sans".to_owned()));

    let cjk_filtered = build_font_picker_sections(UiFontRole::Cjk, "serif", &inv);
    assert!(cjk_filtered.recommended.is_empty());
    assert_eq!(cjk_filtered.installed, vec!["Noto Serif CJK SC"]);

    let cjk_all = build_font_picker_sections(UiFontRole::Cjk, "", &inv);
    assert_eq!(cjk_all.recommended, vec!["Noto Sans CJK SC"]);
    assert_eq!(cjk_all.installed.first().map(String::as_str), Some("Noto Serif CJK SC"));
}

#[test]
fn parses_gnome_and_kde_font_configs() {
    assert_eq!(
        parse_gsettings_font_name("'Adwaita Sans 11'\n"),
        Some("Adwaita Sans".to_owned())
    );
    assert_eq!(
        parse_gsettings_font_name("'Noto Sans Regular 10.5'"),
        Some("Noto Sans".to_owned())
    );
    assert_eq!(parse_gsettings_font_name("''"), None);

    let kde = "[Colors:Window]\nBackgroundNormal=255,255,255\n[General]\nfont=IBM Plex Sans,10,-1,5,400,0,0,0,0,0\n";
    assert_eq!(parse_kdeglobals_font(kde), Some("IBM Plex Sans".to_owned()));
}

#[test]
fn linux_auto_skips_single_weight_variable_fonts_for_multi_weight_latin() {
    let mut inv = make_inventory(
        &[
            "Inter",
            "Adwaita Sans",
            "Source Sans 3",
            "Noto Sans",
            "Noto Sans CJK SC",
        ],
        SystemFontProbe::default(),
    );
    inv.single_weight_families.insert("Inter".to_owned());
    inv.single_weight_families.insert("Adwaita Sans".to_owned());

    let resolved = resolve_ui_typography(
        &UiTypographySettings::default(),
        HostFontPlatform::Linux,
        &inv,
    );
    assert_eq!(resolved.primary_family, "Source Sans 3");
    assert!(resolved.latin_is_fallback);
    assert_eq!(resolved.cjk_family.as_deref(), Some("Noto Sans CJK SC"));
}
