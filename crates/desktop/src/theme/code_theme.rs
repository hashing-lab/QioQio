//! Independent open-source TextMate code highlighting themes adapted for pure-Rust GPUI rendering.
//!
//! All bundled themes originate from `shikijs/textmate-grammars-themes` (`tm-themes` v1.12.12),
//! preserving upstream attribution & licenses in `crates/desktop/assets/code_themes/{ATTRIBUTION.md,NOTICE}`.
//! No JavaScript runtime, Node.js, or WebView is used; JSON themes are parsed lazily in Rust.

use std::collections::HashMap;
use std::sync::OnceLock;

use gpui_kit::{Hsla, rgba};
use serde::{Deserialize, Serialize};

use crate::domain::ResolvedTheme;
use crate::infra::syntax::TokenScope;

/// Persistent code syntax theme preference in `desktop.toml`.
/// Decoupled from the application UI theme; `Auto` maps each UI theme to its curated default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodeThemePreference {
    #[default]
    Auto,
    GithubLight,
    GithubDark,
    RosePineDawn,
    OneDarkPro,
    CatppuccinLatte,
    CatppuccinMocha,
    Dracula,
    Nord,
    TokyoNight,
    GruvboxDark,
    GruvboxLight,
    Monokai,
    MaterialDarker,
    MaterialLighter,
}

/// Resolved concrete code theme identifier (14 curated `tm-themes` themes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeThemeId {
    GithubLight,
    GithubDark,
    RosePineDawn,
    OneDarkPro,
    CatppuccinLatte,
    CatppuccinMocha,
    Dracula,
    Nord,
    TokyoNight,
    GruvboxDark,
    GruvboxLight,
    Monokai,
    MaterialDarker,
    MaterialLighter,
}

impl CodeThemePreference {
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::RosePineDawn,
        Self::OneDarkPro,
        Self::GithubLight,
        Self::GithubDark,
        Self::CatppuccinLatte,
        Self::CatppuccinMocha,
        Self::Dracula,
        Self::Nord,
        Self::TokyoNight,
        Self::GruvboxLight,
        Self::GruvboxDark,
        Self::Monokai,
        Self::MaterialLighter,
        Self::MaterialDarker,
    ];

    #[must_use]
    pub fn id_slug(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::GithubLight => "github-light",
            Self::GithubDark => "github-dark",
            Self::RosePineDawn => "rose-pine-dawn",
            Self::OneDarkPro => "one-dark-pro",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::Dracula => "dracula",
            Self::Nord => "nord",
            Self::TokyoNight => "tokyo-night",
            Self::GruvboxDark => "gruvbox-dark-medium",
            Self::GruvboxLight => "gruvbox-light-medium",
            Self::Monokai => "monokai",
            Self::MaterialDarker => "material-theme-darker",
            Self::MaterialLighter => "material-theme-lighter",
        }
    }

    #[must_use]
    pub fn resolve(self, ui_theme: ResolvedTheme) -> CodeThemeId {
        match self {
            Self::Auto => match ui_theme {
                ResolvedTheme::Light => CodeThemeId::GithubLight,
                ResolvedTheme::Night => CodeThemeId::GithubDark,
                ResolvedTheme::QioQioCream => CodeThemeId::RosePineDawn,
                ResolvedTheme::QioQioMidnight => CodeThemeId::OneDarkPro,
            },
            Self::GithubLight => CodeThemeId::GithubLight,
            Self::GithubDark => CodeThemeId::GithubDark,
            Self::RosePineDawn => CodeThemeId::RosePineDawn,
            Self::OneDarkPro => CodeThemeId::OneDarkPro,
            Self::CatppuccinLatte => CodeThemeId::CatppuccinLatte,
            Self::CatppuccinMocha => CodeThemeId::CatppuccinMocha,
            Self::Dracula => CodeThemeId::Dracula,
            Self::Nord => CodeThemeId::Nord,
            Self::TokyoNight => CodeThemeId::TokyoNight,
            Self::GruvboxDark => CodeThemeId::GruvboxDark,
            Self::GruvboxLight => CodeThemeId::GruvboxLight,
            Self::Monokai => CodeThemeId::Monokai,
            Self::MaterialDarker => CodeThemeId::MaterialDarker,
            Self::MaterialLighter => CodeThemeId::MaterialLighter,
        }
    }

    #[must_use]
    pub fn label_en(self) -> &'static str {
        match self {
            Self::Auto => "Follow app theme",
            Self::GithubLight => CodeThemeId::GithubLight.display_name(),
            Self::GithubDark => CodeThemeId::GithubDark.display_name(),
            Self::RosePineDawn => CodeThemeId::RosePineDawn.display_name(),
            Self::OneDarkPro => CodeThemeId::OneDarkPro.display_name(),
            Self::CatppuccinLatte => CodeThemeId::CatppuccinLatte.display_name(),
            Self::CatppuccinMocha => CodeThemeId::CatppuccinMocha.display_name(),
            Self::Dracula => CodeThemeId::Dracula.display_name(),
            Self::Nord => CodeThemeId::Nord.display_name(),
            Self::TokyoNight => CodeThemeId::TokyoNight.display_name(),
            Self::GruvboxDark => CodeThemeId::GruvboxDark.display_name(),
            Self::GruvboxLight => CodeThemeId::GruvboxLight.display_name(),
            Self::Monokai => CodeThemeId::Monokai.display_name(),
            Self::MaterialDarker => CodeThemeId::MaterialDarker.display_name(),
            Self::MaterialLighter => CodeThemeId::MaterialLighter.display_name(),
        }
    }
}

impl CodeThemeId {
    pub const ALL: &'static [Self] = &[
        Self::RosePineDawn,
        Self::OneDarkPro,
        Self::GithubLight,
        Self::GithubDark,
        Self::CatppuccinLatte,
        Self::CatppuccinMocha,
        Self::Dracula,
        Self::Nord,
        Self::TokyoNight,
        Self::GruvboxLight,
        Self::GruvboxDark,
        Self::Monokai,
        Self::MaterialLighter,
        Self::MaterialDarker,
    ];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::GithubLight => "github-light",
            Self::GithubDark => "github-dark",
            Self::RosePineDawn => "rose-pine-dawn",
            Self::OneDarkPro => "one-dark-pro",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::Dracula => "dracula",
            Self::Nord => "nord",
            Self::TokyoNight => "tokyo-night",
            Self::GruvboxDark => "gruvbox-dark-medium",
            Self::GruvboxLight => "gruvbox-light-medium",
            Self::Monokai => "monokai",
            Self::MaterialDarker => "material-theme-darker",
            Self::MaterialLighter => "material-theme-lighter",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GithubLight => "GitHub Light",
            Self::GithubDark => "GitHub Dark",
            Self::RosePineDawn => "Rosé Pine Dawn",
            Self::OneDarkPro => "One Dark Pro",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::Dracula => "Dracula",
            Self::Nord => "Nord",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::GruvboxLight => "Gruvbox Light",
            Self::Monokai => "Monokai",
            Self::MaterialDarker => "Material Darker",
            Self::MaterialLighter => "Material Lighter",
        }
    }

    #[must_use]
    pub fn as_preference(self) -> CodeThemePreference {
        match self {
            Self::GithubLight => CodeThemePreference::GithubLight,
            Self::GithubDark => CodeThemePreference::GithubDark,
            Self::RosePineDawn => CodeThemePreference::RosePineDawn,
            Self::OneDarkPro => CodeThemePreference::OneDarkPro,
            Self::CatppuccinLatte => CodeThemePreference::CatppuccinLatte,
            Self::CatppuccinMocha => CodeThemePreference::CatppuccinMocha,
            Self::Dracula => CodeThemePreference::Dracula,
            Self::Nord => CodeThemePreference::Nord,
            Self::TokyoNight => CodeThemePreference::TokyoNight,
            Self::GruvboxDark => CodeThemePreference::GruvboxDark,
            Self::GruvboxLight => CodeThemePreference::GruvboxLight,
            Self::Monokai => CodeThemePreference::Monokai,
            Self::MaterialDarker => CodeThemePreference::MaterialDarker,
            Self::MaterialLighter => CodeThemePreference::MaterialLighter,
        }
    }

    #[must_use]
    pub fn raw_json(self) -> &'static str {
        match self {
            Self::GithubLight => include_str!("../../assets/code_themes/github-light.json"),
            Self::GithubDark => include_str!("../../assets/code_themes/github-dark.json"),
            Self::RosePineDawn => include_str!("../../assets/code_themes/rose-pine-dawn.json"),
            Self::OneDarkPro => include_str!("../../assets/code_themes/one-dark-pro.json"),
            Self::CatppuccinLatte => include_str!("../../assets/code_themes/catppuccin-latte.json"),
            Self::CatppuccinMocha => include_str!("../../assets/code_themes/catppuccin-mocha.json"),
            Self::Dracula => include_str!("../../assets/code_themes/dracula.json"),
            Self::Nord => include_str!("../../assets/code_themes/nord.json"),
            Self::TokyoNight => include_str!("../../assets/code_themes/tokyo-night.json"),
            Self::GruvboxDark => include_str!("../../assets/code_themes/gruvbox-dark-medium.json"),
            Self::GruvboxLight => {
                include_str!("../../assets/code_themes/gruvbox-light-medium.json")
            }
            Self::Monokai => include_str!("../../assets/code_themes/monokai.json"),
            Self::MaterialDarker => {
                include_str!("../../assets/code_themes/material-theme-darker.json")
            }
            Self::MaterialLighter => {
                include_str!("../../assets/code_themes/material-theme-lighter.json")
            }
        }
    }

    #[must_use]
    pub fn palette(self) -> CodeThemePalette {
        *loaded_palette_cell(self).get_or_init(|| parse_tm_theme(self))
    }
}

fn loaded_palette_cell(id: CodeThemeId) -> &'static OnceLock<CodeThemePalette> {
    static GITHUB_LIGHT: OnceLock<CodeThemePalette> = OnceLock::new();
    static GITHUB_DARK: OnceLock<CodeThemePalette> = OnceLock::new();
    static ROSE_PINE_DAWN: OnceLock<CodeThemePalette> = OnceLock::new();
    static ONE_DARK_PRO: OnceLock<CodeThemePalette> = OnceLock::new();
    static CATPPUCCIN_LATTE: OnceLock<CodeThemePalette> = OnceLock::new();
    static CATPPUCCIN_MOCHA: OnceLock<CodeThemePalette> = OnceLock::new();
    static DRACULA: OnceLock<CodeThemePalette> = OnceLock::new();
    static NORD: OnceLock<CodeThemePalette> = OnceLock::new();
    static TOKYO_NIGHT: OnceLock<CodeThemePalette> = OnceLock::new();
    static GRUVBOX_DARK: OnceLock<CodeThemePalette> = OnceLock::new();
    static GRUVBOX_LIGHT: OnceLock<CodeThemePalette> = OnceLock::new();
    static MONOKAI: OnceLock<CodeThemePalette> = OnceLock::new();
    static MATERIAL_DARKER: OnceLock<CodeThemePalette> = OnceLock::new();
    static MATERIAL_LIGHTER: OnceLock<CodeThemePalette> = OnceLock::new();
    match id {
        CodeThemeId::GithubLight => &GITHUB_LIGHT,
        CodeThemeId::GithubDark => &GITHUB_DARK,
        CodeThemeId::RosePineDawn => &ROSE_PINE_DAWN,
        CodeThemeId::OneDarkPro => &ONE_DARK_PRO,
        CodeThemeId::CatppuccinLatte => &CATPPUCCIN_LATTE,
        CodeThemeId::CatppuccinMocha => &CATPPUCCIN_MOCHA,
        CodeThemeId::Dracula => &DRACULA,
        CodeThemeId::Nord => &NORD,
        CodeThemeId::TokyoNight => &TOKYO_NIGHT,
        CodeThemeId::GruvboxDark => &GRUVBOX_DARK,
        CodeThemeId::GruvboxLight => &GRUVBOX_LIGHT,
        CodeThemeId::Monokai => &MONOKAI,
        CodeThemeId::MaterialDarker => &MATERIAL_DARKER,
        CodeThemeId::MaterialLighter => &MATERIAL_LIGHTER,
    }
}

/// Resolved pure-Rust palette extracted from a `tm-themes` TextMate theme JSON.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CodeThemePalette {
    pub id: CodeThemeId,
    pub is_dark: bool,
    pub bg: Hsla,
    pub header_bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
    pub line_number: Hsla,
    pub indent_guide: Hsla,
    pub bracket_colors: [Hsla; 4],
    pub plain: Hsla,
    pub keyword: Hsla,
    pub ty: Hsla,
    pub function: Hsla,
    pub string: Hsla,
    pub escape: Hsla,
    pub number: Hsla,
    pub boolean: Hsla,
    pub null_literal: Hsla,
    pub comment: Hsla,
    pub operator: Hsla,
    pub punctuation: Hsla,
    pub property: Hsla,
    pub r#macro: Hsla,
    pub tag: Hsla,
    pub diff_added: Hsla,
    pub diff_removed: Hsla,
}

impl CodeThemePalette {
    #[must_use]
    pub fn color(&self, scope: TokenScope) -> Hsla {
        match scope {
            TokenScope::Plain => self.plain,
            TokenScope::Keyword => self.keyword,
            TokenScope::Type => self.ty,
            TokenScope::Function => self.function,
            TokenScope::String => self.string,
            TokenScope::Escape => self.escape,
            TokenScope::Number => self.number,
            TokenScope::Boolean => self.boolean,
            TokenScope::Null => self.null_literal,
            TokenScope::Comment => self.comment,
            TokenScope::Operator => self.operator,
            TokenScope::Punctuation => self.punctuation,
            TokenScope::Property => self.property,
            TokenScope::Macro => self.r#macro,
            TokenScope::Tag => self.tag,
            TokenScope::DiffAdded => self.diff_added,
            TokenScope::DiffRemoved => self.diff_removed,
        }
    }

    #[must_use]
    pub fn bracket_color(&self, depth: usize) -> Hsla {
        self.bracket_colors[depth % self.bracket_colors.len()]
    }
}

#[derive(Deserialize)]
struct RawTmTheme {
    #[serde(rename = "type")]
    theme_type: Option<String>,
    #[serde(default)]
    colors: HashMap<String, String>,
    #[serde(default, rename = "tokenColors")]
    token_colors: Vec<RawTokenColor>,
}

#[derive(Deserialize)]
struct RawTokenColor {
    scope: Option<RawScope>,
    settings: Option<RawTokenSettings>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawScope {
    Single(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
struct RawTokenSettings {
    foreground: Option<String>,
}

fn parse_hex_color(raw: &str) -> Option<(u8, u8, u8, u8)> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((r, g, b, 255))
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            Some((r, g, b, a))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some((r, g, b, a))
        }
        _ => None,
    }
}

fn rgba_tuple_to_hsla((r, g, b, a): (u8, u8, u8, u8)) -> Hsla {
    let packed = ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32);
    rgba(packed).into()
}

fn blend_rgb(a: (u8, u8, u8, u8), b: (u8, u8, u8, u8), weight_b: f32) -> (u8, u8, u8, u8) {
    let t = weight_b.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| ((x as f32) * (1.0 - t) + (y as f32) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2), 255)
}

fn is_dark_rgb((r, g, b, _): (u8, u8, u8, u8)) -> bool {
    let luma = 0.2126 * (r as f32) + 0.7152 * (g as f32) + 0.0722 * (b as f32);
    luma < 128.0
}

fn score_scope_match(raw_scope: &str, patterns: &[&str]) -> Option<usize> {
    let token = raw_scope.trim();
    let head = token.split_whitespace().last().unwrap_or(token);
    for (idx, pat) in patterns.iter().enumerate() {
        let base_weight = (patterns.len() - idx) * 10;
        if head == *pat {
            return Some(base_weight + 5);
        }
        if head.starts_with(pat)
            && head
                .as_bytes()
                .get(pat.len())
                .is_some_and(|&ch| ch == b'.')
        {
            return Some(base_weight + 2);
        }
        if pat.starts_with(head)
            && pat
                .as_bytes()
                .get(head.len())
                .is_some_and(|&ch| ch == b'.')
        {
            return Some(base_weight);
        }
    }
    None
}

fn best_token_color(token_colors: &[RawTokenColor], patterns: &[&str]) -> Option<(u8, u8, u8, u8)> {
    let mut best: Option<(usize, (u8, u8, u8, u8))> = None;
    for entry in token_colors {
        let Some(fg_hex) = entry
            .settings
            .as_ref()
            .and_then(|s| s.foreground.as_deref())
        else {
            continue;
        };
        let Some(rgba_col) = parse_hex_color(fg_hex) else {
            continue;
        };
        let scopes: Vec<&str> = match &entry.scope {
            Some(RawScope::Single(s)) => s.split(',').collect(),
            Some(RawScope::List(v)) => v.iter().flat_map(|s| s.split(',')).collect(),
            None => continue,
        };
        for scope in scopes {
            if let Some(score) = score_scope_match(scope, patterns)
                && best.is_none_or(|(prev_score, _)| score >= prev_score)
            {
                best = Some((score, rgba_col));
            }
        }
    }
    best.map(|(_, c)| c)
}

fn default_plain_token_color(token_colors: &[RawTokenColor]) -> Option<(u8, u8, u8, u8)> {
    for entry in token_colors {
        let is_unscoped = match &entry.scope {
            None => true,
            Some(RawScope::Single(s)) => s.trim().is_empty(),
            Some(RawScope::List(v)) => v.is_empty(),
        };
        if is_unscoped
            && let Some(fg) = entry
                .settings
                .as_ref()
                .and_then(|s| s.foreground.as_deref())
            && let Some(col) = parse_hex_color(fg)
        {
            return Some(col);
        }
    }
    None
}

fn parse_tm_theme(id: CodeThemeId) -> CodeThemePalette {
    let parsed: RawTmTheme = serde_json::from_str(id.raw_json())
        .unwrap_or_else(|e| panic!("failed parsing bundled tm-themes JSON {}: {e}", id.slug()));

    let bg_rgb = parsed
        .colors
        .get("editor.background")
        .and_then(|s| parse_hex_color(s))
        .unwrap_or((32, 36, 44, 255));
    let is_dark = parsed
        .theme_type
        .as_deref()
        .map(|t| t.eq_ignore_ascii_case("dark"))
        .unwrap_or_else(|| is_dark_rgb(bg_rgb));

    let editor_fg = parsed
        .colors
        .get("editor.foreground")
        .and_then(|s| parse_hex_color(s))
        .or_else(|| default_plain_token_color(&parsed.token_colors))
        .unwrap_or(if is_dark {
            (226, 230, 238, 255)
        } else {
            (36, 41, 47, 255)
        });

    let plain_rgb = best_token_color(
        &parsed.token_colors,
        &["variable", "source", "punctuation"],
    )
    .filter(|&c| c != bg_rgb)
    .unwrap_or(editor_fg);

    // Ensure high-contrast base text (Material Lighter's `editor.foreground` is `#90A4AE`,
    // while its `source`/variables are crisp dark slate).
    let fg_rgb = if !is_dark && is_dark_rgb(plain_rgb) && !is_dark_rgb(editor_fg) {
        plain_rgb
    } else {
        editor_fg
    };

    let line_num_rgb = parsed
        .colors
        .get("editorLineNumber.foreground")
        .and_then(|s| parse_hex_color(s))
        .unwrap_or_else(|| blend_rgb(bg_rgb, fg_rgb, 0.42));

    let header_rgb = parsed
        .colors
        .get("editorGroupHeader.tabsBackground")
        .or_else(|| parsed.colors.get("tab.inactiveBackground"))
        .and_then(|s| parse_hex_color(s))
        .filter(|&c| c != bg_rgb)
        .unwrap_or_else(|| blend_rgb(bg_rgb, fg_rgb, if is_dark { 0.045 } else { 0.035 }));

    let border_rgb = parsed
        .colors
        .get("editorWidget.border")
        .or_else(|| parsed.colors.get("panel.border"))
        .and_then(|s| parse_hex_color(s))
        .unwrap_or_else(|| blend_rgb(bg_rgb, fg_rgb, if is_dark { 0.14 } else { 0.12 }));

    let pick = |patterns: &[&str], fallback: (u8, u8, u8, u8)| {
        best_token_color(&parsed.token_colors, patterns).unwrap_or(fallback)
    };

    let keyword_rgb = pick(
        &["keyword.control", "keyword", "storage.type", "storage.modifier"],
        fg_rgb,
    );
    let type_rgb = pick(
        &[
            "entity.name.type",
            "support.type",
            "entity.name.class",
            "storage.type.primitive",
        ],
        keyword_rgb,
    );
    let function_rgb = pick(
        &[
            "entity.name.function",
            "support.function",
            "meta.function-call",
        ],
        type_rgb,
    );
    let string_rgb = pick(&["string.quoted", "string"], fg_rgb);
    let number_rgb = pick(&["constant.numeric", "constant.language"], string_rgb);
    let boolean_rgb = pick(
        &[
            "constant.language.boolean",
            "constant.language.json",
            "constant.language",
        ],
        number_rgb,
    );
    let null_rgb = pick(
        &[
            "constant.language.null",
            "constant.language.undefined",
            "constant.language.json",
            "constant.language",
        ],
        keyword_rgb,
    );
    let comment_rgb = pick(
        &["comment", "punctuation.definition.comment"],
        line_num_rgb,
    );
    let operator_rgb = pick(
        &["keyword.operator", "punctuation.accessor", "punctuation"],
        keyword_rgb,
    );
    let punctuation_rgb = best_token_color(
        &parsed.token_colors,
        &[
            "punctuation.separator.dictionary.key-value.json",
            "punctuation.separator.key-value",
            "punctuation.separator",
            "punctuation.definition.dictionary",
            "punctuation",
        ],
    )
    .filter(|&c| c != bg_rgb && c != string_rgb)
    .map(|c| {
        // Keep structural chrome subtly quieter than main identifiers while legible.
        if c == fg_rgb || c == plain_rgb {
            blend_rgb(bg_rgb, fg_rgb, if is_dark { 0.56 } else { 0.54 })
        } else {
            c
        }
    })
    .unwrap_or_else(|| blend_rgb(bg_rgb, fg_rgb, if is_dark { 0.56 } else { 0.54 }));

    let property_rgb = {
        let candidate = pick(
            &[
                "support.type.property-name.json",
                "support.type.property-name",
                "meta.object-literal.key",
                "variable.other.property",
                "entity.other.attribute-name",
            ],
            function_rgb,
        );
        // Guarantee JSON keys remain visually distinct from string values across all 14 themes.
        if candidate == string_rgb {
            if function_rgb != string_rgb {
                function_rgb
            } else if keyword_rgb != string_rgb {
                keyword_rgb
            } else {
                type_rgb
            }
        } else {
            candidate
        }
    };
    let macro_rgb = pick(
        &[
            "entity.name.function.macro",
            "support.macro",
            "meta.attribute",
            "entity.name.tag",
            "support.constant",
        ],
        type_rgb,
    );
    let escape_rgb = {
        let candidate = pick(
            &[
                "constant.character.escape",
                "constant.character",
                "string.regexp",
            ],
            operator_rgb,
        );
        if candidate == string_rgb {
            if macro_rgb != string_rgb {
                macro_rgb
            } else {
                keyword_rgb
            }
        } else {
            candidate
        }
    };
    let tag_rgb = pick(
        &[
            "entity.name.tag",
            "entity.name.section",
            "markup.heading",
            "support.type.property-name.table",
        ],
        keyword_rgb,
    );
    let diff_added_rgb = pick(
        &["markup.inserted.diff", "markup.inserted", "string.quoted"],
        if is_dark {
            (134, 214, 146, 255)
        } else {
            (26, 127, 55, 255)
        },
    );
    let diff_removed_rgb = pick(
        &["markup.deleted.diff", "markup.deleted", "invalid.deprecated"],
        if is_dark {
            (238, 118, 128, 255)
        } else {
            (196, 54, 68, 255)
        },
    );

    let indent_guide_rgb = parsed
        .colors
        .get("editorIndentGuide.background1")
        .or_else(|| parsed.colors.get("editorIndentGuide.background"))
        .and_then(|s| parse_hex_color(s))
        .filter(|&c| c != bg_rgb && c.3 > 20)
        .unwrap_or_else(|| blend_rgb(bg_rgb, fg_rgb, if is_dark { 0.14 } else { 0.12 }));

    let bracket_defaults = [property_rgb, keyword_rgb, function_rgb, number_rgb];
    let bracket_keys = [
        "editorBracketHighlight.foreground1",
        "editorBracketHighlight.foreground2",
        "editorBracketHighlight.foreground3",
        "editorBracketHighlight.foreground4",
    ];
    let mut bracket_colors = [rgba_tuple_to_hsla(punctuation_rgb); 4];
    for (idx, (key, fallback)) in bracket_keys.iter().zip(bracket_defaults).enumerate() {
        let rgb = parsed
            .colors
            .get(*key)
            .and_then(|s| parse_hex_color(s))
            .filter(|&c| c != bg_rgb && c.3 > 40)
            .unwrap_or(fallback);
        bracket_colors[idx] = rgba_tuple_to_hsla(rgb);
    }

    CodeThemePalette {
        id,
        is_dark,
        bg: rgba_tuple_to_hsla(bg_rgb),
        header_bg: rgba_tuple_to_hsla(header_rgb),
        border: rgba_tuple_to_hsla(border_rgb),
        fg: rgba_tuple_to_hsla(fg_rgb),
        line_number: rgba_tuple_to_hsla(line_num_rgb),
        indent_guide: rgba_tuple_to_hsla(indent_guide_rgb),
        bracket_colors,
        plain: rgba_tuple_to_hsla(plain_rgb),
        keyword: rgba_tuple_to_hsla(keyword_rgb),
        ty: rgba_tuple_to_hsla(type_rgb),
        function: rgba_tuple_to_hsla(function_rgb),
        string: rgba_tuple_to_hsla(string_rgb),
        escape: rgba_tuple_to_hsla(escape_rgb),
        number: rgba_tuple_to_hsla(number_rgb),
        boolean: rgba_tuple_to_hsla(boolean_rgb),
        null_literal: rgba_tuple_to_hsla(null_rgb),
        comment: rgba_tuple_to_hsla(comment_rgb),
        operator: rgba_tuple_to_hsla(operator_rgb),
        punctuation: rgba_tuple_to_hsla(punctuation_rgb),
        property: rgba_tuple_to_hsla(property_rgb),
        r#macro: rgba_tuple_to_hsla(macro_rgb),
        tag: rgba_tuple_to_hsla(tag_rgb),
        diff_added: rgba_tuple_to_hsla(diff_added_rgb),
        diff_removed: rgba_tuple_to_hsla(diff_removed_rgb),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_14_tm_themes_parse_with_distinct_syntax_colors() {
        for &id in CodeThemeId::ALL {
            let p = id.palette();
            assert_eq!(p.id, id);
            assert_ne!(
                p.keyword, p.bg,
                "keyword matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.string, p.bg,
                "string matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.comment, p.bg,
                "comment matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.keyword, p.comment,
                "keyword matches comment for {}",
                id.display_name()
            );
            assert_ne!(
                p.string, p.keyword,
                "string matches keyword for {}",
                id.display_name()
            );
            assert_ne!(
                p.property, p.string,
                "JSON property key must stay distinct from string value for {}",
                id.display_name()
            );
            assert_ne!(
                p.boolean, p.bg,
                "boolean matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.null_literal, p.bg,
                "null matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.punctuation, p.bg,
                "punctuation matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.escape, p.bg,
                "escape matches bg for {}",
                id.display_name()
            );
            assert_ne!(
                p.escape, p.string,
                "escape sequence should contrast against string literal for {}",
                id.display_name()
            );
            assert_ne!(
                p.tag, p.bg,
                "tag matches bg for {}",
                id.display_name()
            );
        }
    }

    #[test]
    fn auto_code_theme_maps_all_four_ui_themes_to_curated_defaults() {
        assert_eq!(
            CodeThemePreference::Auto.resolve(ResolvedTheme::Light),
            CodeThemeId::GithubLight
        );
        assert_eq!(
            CodeThemePreference::Auto.resolve(ResolvedTheme::Night),
            CodeThemeId::GithubDark
        );
        assert_eq!(
            CodeThemePreference::Auto.resolve(ResolvedTheme::QioQioCream),
            CodeThemeId::RosePineDawn
        );
        assert_eq!(
            CodeThemePreference::Auto.resolve(ResolvedTheme::QioQioMidnight),
            CodeThemeId::OneDarkPro
        );
    }
}
