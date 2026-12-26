//! Semantic file-type & programming-language icons (pure-vector SVG + Lucide metadata).
//!
//! Shared across inline clickable Markdown file/directory links (`qioqio-icon://<kind>`),
//! turn-end file changes cards, File Tree rows, DiffPanel file lists, work-log entries,
//! and right-dock file tabs so every language carries a crisp, recognizable icon.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::{
    AnyElement, Hsla, Image, ImageFormat, IntoElement as _, ObjectFit, ParentElement as _, Pixels,
    Styled as _, StyledImage as _, div, img, rgb,
};

use crate::theme::DesktopPalette;

pub(crate) const QIOQIO_ICON_SCHEME: &str = "qioqio-icon://";

/// Canonical language / file-type icon category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileIconKind {
    Solidity,
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    Kotlin,
    Swift,
    Zig,
    Ruby,
    Php,
    CSharp,
    Html,
    Css,
    Shell,
    Json,
    Config,
    Sql,
    Markdown,
    Image,
    Lock,
    Archive,
    Directory,
    Generic,
}

impl FileIconKind {
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Solidity => "sol",
            Self::Rust => "rs",
            Self::TypeScript => "ts",
            Self::JavaScript => "js",
            Self::Python => "py",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Java => "java",
            Self::Kotlin => "kt",
            Self::Swift => "swift",
            Self::Zig => "zig",
            Self::Ruby => "rb",
            Self::Php => "php",
            Self::CSharp => "cs",
            Self::Html => "html",
            Self::Css => "css",
            Self::Shell => "sh",
            Self::Json => "json",
            Self::Config => "config",
            Self::Sql => "sql",
            Self::Markdown => "md",
            Self::Image => "img",
            Self::Lock => "lock",
            Self::Archive => "archive",
            Self::Directory => "dir",
            Self::Generic => "file",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "sol" => Self::Solidity,
            "rs" => Self::Rust,
            "ts" => Self::TypeScript,
            "js" => Self::JavaScript,
            "py" => Self::Python,
            "go" => Self::Go,
            "c" => Self::C,
            "cpp" => Self::Cpp,
            "java" => Self::Java,
            "kt" => Self::Kotlin,
            "swift" => Self::Swift,
            "zig" => Self::Zig,
            "rb" => Self::Ruby,
            "php" => Self::Php,
            "cs" => Self::CSharp,
            "html" => Self::Html,
            "css" => Self::Css,
            "sh" => Self::Shell,
            "json" => Self::Json,
            "config" => Self::Config,
            "sql" => Self::Sql,
            "md" => Self::Markdown,
            "img" => Self::Image,
            "lock" => Self::Lock,
            "archive" => Self::Archive,
            "dir" => Self::Directory,
            "file" => Self::Generic,
            _ => return None,
        })
    }
}

/// Resolved vector icon + muted theme-aware tint for a file path.
#[derive(Clone, Copy, Debug)]
pub struct FileTypeIconSpec {
    pub kind: FileIconKind,
    pub icon: LucideIcon,
    pub color: Hsla,
}

/// Strips trailing `:line` / `:start-end` suffixes (e.g. `src/engine.rs:70-120`)
/// so file extension matching works on tool targets as well as plain paths.
pub(crate) fn strip_path_line_suffix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.rsplit_once(':')
        && !head.is_empty()
        && !tail.is_empty()
        && tail
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ',' | 'L' | 'l'))
    {
        head
    } else {
        trimmed
    }
}

/// Resolves the semantic [`FileIconKind`] for a file path (stripping optional `:line` suffixes).
#[must_use]
pub fn file_icon_kind_for_path(path: &str) -> FileIconKind {
    let clean = strip_path_line_suffix(path);
    if clean.ends_with('/') {
        return FileIconKind::Directory;
    }
    let p = Path::new(clean);
    let file_name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(clean)
        .to_ascii_lowercase();
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match file_name.as_str() {
        "cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "uv.lock"
        | "poetry.lock" => return FileIconKind::Lock,
        "cargo.toml" => return FileIconKind::Rust,
        "dockerfile" | "makefile" | "justfile" | "procfile" => return FileIconKind::Shell,
        "package.json" | "tsconfig.json" | "biome.json" => return FileIconKind::Json,
        _ if file_name.starts_with(".env") => return FileIconKind::Lock,
        _ => {}
    }

    match ext.as_str() {
        "sol" | "yul" => FileIconKind::Solidity,
        "rs" => FileIconKind::Rust,
        "ts" | "tsx" | "mts" | "cts" => FileIconKind::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => FileIconKind::JavaScript,
        "py" | "pyi" | "ipynb" => FileIconKind::Python,
        "go" => FileIconKind::Go,
        "c" | "h" => FileIconKind::C,
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => FileIconKind::Cpp,
        "java" => FileIconKind::Java,
        "kt" | "kts" => FileIconKind::Kotlin,
        "swift" => FileIconKind::Swift,
        "zig" => FileIconKind::Zig,
        "rb" => FileIconKind::Ruby,
        "php" => FileIconKind::Php,
        "cs" => FileIconKind::CSharp,
        "html" | "htm" | "vue" | "svelte" | "astro" => FileIconKind::Html,
        "css" | "scss" | "sass" | "less" => FileIconKind::Css,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => FileIconKind::Shell,
        "json" | "jsonc" | "json5" | "jsonl" => FileIconKind::Json,
        "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" | "xml" => FileIconKind::Config,
        "sql" | "csv" | "tsv" | "sqlite" | "db" => FileIconKind::Sql,
        "md" | "mdx" | "rst" | "adoc" => FileIconKind::Markdown,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => FileIconKind::Image,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => FileIconKind::Archive,
        "lock" => FileIconKind::Lock,
        _ => FileIconKind::Generic,
    }
}

fn kind_hex_color(kind: FileIconKind, dark: bool) -> (&'static str, u32) {
    match (kind, dark) {
        (FileIconKind::Solidity, false) => ("#5568D9", 0x5568D9),
        (FileIconKind::Solidity, true) => ("#8AA2FF", 0x8AA2FF),
        (FileIconKind::Rust, false) => ("#C24D2C", 0xC24D2C),
        (FileIconKind::Rust, true) => ("#E67D5E", 0xE67D5E),
        (FileIconKind::TypeScript, false) => ("#2B6CB0", 0x2B6CB0),
        (FileIconKind::TypeScript, true) => ("#68A4E6", 0x68A4E6),
        (FileIconKind::JavaScript, false) => ("#B5820E", 0xB5820E),
        (FileIconKind::JavaScript, true) => ("#EBC248", 0xEBC248),
        (FileIconKind::Python, false) => ("#3572A5", 0x3572A5),
        (FileIconKind::Python, true) => ("#6DA7DB", 0x6DA7DB),
        (FileIconKind::Go, false) => ("#0A87A3", 0x0A87A3),
        (FileIconKind::Go, true) => ("#58C6DE", 0x58C6DE),
        (FileIconKind::C, false) => ("#4A629B", 0x4A629B),
        (FileIconKind::C, true) => ("#869FD9", 0x869FD9),
        (FileIconKind::Cpp, false) => ("#475BA3", 0x475BA3),
        (FileIconKind::Cpp, true) => ("#899DE3", 0x899DE3),
        (FileIconKind::Java, false) => ("#B8522E", 0xB8522E),
        (FileIconKind::Java, true) => ("#E4825F", 0xE4825F),
        (FileIconKind::Kotlin, false) => ("#7B52B8", 0x7B52B8),
        (FileIconKind::Kotlin, true) => ("#B48CEB", 0xB48CEB),
        (FileIconKind::Swift, false) => ("#CC4F2B", 0xCC4F2B),
        (FileIconKind::Swift, true) => ("#F08262", 0xF08262),
        (FileIconKind::Zig, false) => ("#BD7618", 0xBD7618),
        (FileIconKind::Zig, true) => ("#EBA94E", 0xEBA94E),
        (FileIconKind::Ruby, false) => ("#B5323E", 0xB5323E),
        (FileIconKind::Ruby, true) => ("#E56B76", 0xE56B76),
        (FileIconKind::Php, false) => ("#6267B3", 0x6267B3),
        (FileIconKind::Php, true) => ("#9BA0E8", 0x9BA0E8),
        (FileIconKind::CSharp, false) => ("#2C7A4D", 0x2C7A4D),
        (FileIconKind::CSharp, true) => ("#65BE8A", 0x65BE8A),
        (FileIconKind::Html, false) => ("#C25236", 0xC25236),
        (FileIconKind::Html, true) => ("#E88368", 0xE88368),
        (FileIconKind::Css, false) => ("#525CB3", 0x525CB3),
        (FileIconKind::Css, true) => ("#8E97E8", 0x8E97E8),
        (FileIconKind::Shell, false) => ("#2D7A58", 0x2D7A58),
        (FileIconKind::Shell, true) => ("#68BF96", 0x68BF96),
        (FileIconKind::Json, false) => ("#9A6A22", 0x9A6A22),
        (FileIconKind::Json, true) => ("#D8A85B", 0xD8A85B),
        (FileIconKind::Config, false) => ("#7556A3", 0x7556A3),
        (FileIconKind::Config, true) => ("#B092DE", 0xB092DE),
        (FileIconKind::Sql, false) => ("#2D7B7A", 0x2D7B7A),
        (FileIconKind::Sql, true) => ("#6ABBB9", 0x6ABBB9),
        (FileIconKind::Markdown, false) => ("#3E6991", 0x3E6991),
        (FileIconKind::Markdown, true) => ("#7EAAD4", 0x7EAAD4),
        (FileIconKind::Image, false) => ("#965482", 0x965482),
        (FileIconKind::Image, true) => ("#CF8BBA", 0xCF8BBA),
        (FileIconKind::Directory, false) => ("#C48324", 0xC48324),
        (FileIconKind::Directory, true) => ("#E5AF58", 0xE5AF58),
        (FileIconKind::Lock | FileIconKind::Archive | FileIconKind::Generic, false) => {
            ("#6E7681", 0x6E7681)
        }
        (FileIconKind::Lock | FileIconKind::Archive | FileIconKind::Generic, true) => {
            ("#969FA8", 0x969FA8)
        }
    }
}

/// Builds pure-vector SVG inner geometry inside a `0..16 × 0..16` coordinate box
/// (zero `<text>` tags so GPUI's `resvg` renders crisp icons deterministically on all OSes).
fn svg_inner_for_kind(kind: FileIconKind, dark: bool) -> String {
    let (c, _) = kind_hex_color(kind, dark);
    let inv = if dark { "#141820" } else { "#FFFFFF" };
    match kind {
        // Solidity / Ethereum faceted diamond
        FileIconKind::Solidity => format!(
            concat!(
                r#"<polygon points="8,1 3.3,8.1 8,10.7" fill="{c}" opacity="0.72"/>"#,
                r#"<polygon points="8,1 12.7,8.1 8,10.7" fill="{c}"/>"#,
                r#"<polygon points="8,15 3.3,9.5 8,12" fill="{c}" opacity="0.72"/>"#,
                r#"<polygon points="8,15 12.7,9.5 8,12" fill="{c}"/>"#,
            ),
            c = c
        ),
        // Rust gear wheel
        FileIconKind::Rust => format!(
            concat!(
                r#"<circle cx="8" cy="8" r="4.8" fill="none" stroke="{c}" stroke-width="2"/>"#,
                r#"<circle cx="8" cy="8" r="1.7" fill="{c}"/>"#,
                r#"<path d="M8 1.2v2.1M8 12.7v2.1M1.2 8h2.1M12.7 8h2.1M3.2 3.2l1.5 1.5M11.3 11.3l1.5 1.5M12.8 3.2l-1.5 1.5M4.7 11.3l-1.5 1.5" stroke="{c}" stroke-width="1.6" stroke-linecap="round"/>"#,
            ),
            c = c
        ),
        // TypeScript badge with geometric TS strokes
        FileIconKind::TypeScript => format!(
            concat!(
                r#"<rect x="1.5" y="1.5" width="13" height="13" rx="2.6" fill="{c}"/>"#,
                r#"<path d="M3.6 6.1h4.1M5.65 6.1v5.3" stroke="{inv}" stroke-width="1.45" stroke-linecap="round"/>"#,
                r#"<path d="M12.2 6.8c-.4-.6-1-.8-1.7-.8-.9 0-1.5.5-1.5 1.2 0 .7.5 1 1.5 1.2 1.1.2 1.8.6 1.8 1.5 0 .9-.8 1.5-1.9 1.5-.9 0-1.6-.3-2-.9" fill="none" stroke="{inv}" stroke-width="1.35" stroke-linecap="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // JavaScript badge with geometric JS strokes
        FileIconKind::JavaScript => format!(
            concat!(
                r#"<rect x="1.5" y="1.5" width="13" height="13" rx="2.6" fill="{c}"/>"#,
                r#"<path d="M6.8 5.8v4.1c0 1-.6 1.6-1.5 1.6-.6 0-1.1-.3-1.4-.7" fill="none" stroke="{inv}" stroke-width="1.45" stroke-linecap="round"/>"#,
                r#"<path d="M12.2 6.7c-.4-.6-1-.8-1.6-.8-.9 0-1.5.5-1.5 1.2 0 .7.5 1 1.5 1.2 1.1.2 1.7.6 1.7 1.5 0 .9-.8 1.5-1.8 1.5-.9 0-1.6-.3-2-.9" fill="none" stroke="{inv}" stroke-width="1.35" stroke-linecap="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // Python interlocking blue + gold blocks
        FileIconKind::Python => {
            let gold = if dark { "#F0CA58" } else { "#D4A11E" };
            format!(
                concat!(
                    r#"<path d="M7.9 1.5c-2.6 0-2.9 1.1-2.9 2.4v1.5h3.2v.6H4.1C2.6 6 1.6 7 1.6 8.8c0 1.7.9 2.6 2.3 2.6h1.1V9.7c0-1.3 1-2.3 2.4-2.3h3.2c1 0 1.8-.8 1.8-1.8V3.9c0-1.4-.9-2.4-4.5-2.4z" fill="{c}"/>"#,
                    r#"<path d="M8.1 14.5c2.6 0 2.9-1.1 2.9-2.4v-1.5H7.8V10h4.1c1.5 0 2.5-1 2.5-2.8 0-1.7-.9-2.6-2.3-2.6H11v1.7c0 1.3-1 2.3-2.4 2.3H5.4c-1 0-1.8.8-1.8 1.8v1.7c0 1.4.9 2.4 4.5 2.4z" fill="{gold}"/>"#,
                    r#"<circle cx="6.4" cy="3.6" r="0.8" fill="{inv}"/>"#,
                    r#"<circle cx="9.6" cy="12.4" r="0.8" fill="{inv}"/>"#,
                ),
                c = c,
                gold = gold,
                inv = inv
            )
        }
        // Go rounded pill with geometric GO strokes
        FileIconKind::Go => format!(
            concat!(
                r#"<rect x="1.2" y="3" width="13.6" height="10" rx="4.8" fill="{c}"/>"#,
                r#"<path d="M7.3 6.6a2.1 2.1 0 1 0 .2 2.8V8.1H5.9" fill="none" stroke="{inv}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#,
                r#"<circle cx="11.1" cy="8" r="2" fill="none" stroke="{inv}" stroke-width="1.35"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // C hexagon badge
        FileIconKind::C => format!(
            concat!(
                r#"<polygon points="8,1.2 14,4.6 14,11.4 8,14.8 2,11.4 2,4.6" fill="{c}"/>"#,
                r#"<path d="M10.3 6.2a2.8 2.8 0 1 0 0 3.6" fill="none" stroke="{inv}" stroke-width="1.7" stroke-linecap="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // C++ hexagon badge with +
        FileIconKind::Cpp => format!(
            concat!(
                r#"<polygon points="8,1.2 14,4.6 14,11.4 8,14.8 2,11.4 2,4.6" fill="{c}"/>"#,
                r#"<path d="M8.5 6.3a2.4 2.4 0 1 0 0 3.4" fill="none" stroke="{inv}" stroke-width="1.5" stroke-linecap="round"/>"#,
                r#"<path d="M10.9 6.6v2.8M9.5 8h2.8" stroke="{inv}" stroke-width="1.3" stroke-linecap="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // Java cup + steam
        FileIconKind::Java => format!(
            concat!(
                r#"<path d="M4.2 6.8h6.4v3.4a3.2 3.2 0 0 1-6.4 0V6.8z" fill="{c}"/>"#,
                r#"<path d="M10.6 7.6h1.3a1.4 1.4 0 0 1 0 2.8h-1.3" fill="none" stroke="{c}" stroke-width="1.3"/>"#,
                r#"<path d="M3.2 14h8.6" stroke="{c}" stroke-width="1.4" stroke-linecap="round"/>"#,
                r#"<path d="M6.2 4.8c0-.9.8-1.1.8-2M8.8 4.8c0-.9.8-1.1.8-2" fill="none" stroke="{c}" stroke-width="1.2" stroke-linecap="round"/>"#,
            ),
            c = c
        ),
        // Kotlin folded ribbon
        FileIconKind::Kotlin => format!(
            concat!(
                r#"<polygon points="2,2 14,2 8,8 14,14 2,14" fill="{c}"/>"#,
                r#"<polygon points="2,2 8.5,2 2,8.5" fill="{inv}" opacity="0.24"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // Swift wing curve
        FileIconKind::Swift => format!(
            concat!(
                r#"<rect x="1.5" y="1.5" width="13" height="13" rx="3" fill="{c}"/>"#,
                r#"<path d="M4 10.6c2.2 1.3 5.2 1 6.9-.8.6-.6 1-1.3 1.2-2.1-.6 1-1.6 1.5-2.7 1.3 1.4-.9 2-2.6 1.3-4.2-.2 1.6-1.4 2.7-3 3.1C6.2 6.8 5 5.4 4.5 4.2c.6 1.9 1.6 3.5 3.1 4.6-1.3-.3-2.5-1-3.4-1.9.7 1.5 1.9 2.7 3.4 3.4-1.3.4-2.5.4-3.6.3z" fill="{inv}"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // Zig lightning Z
        FileIconKind::Zig => format!(
            r#"<path d="M3 4h10l-7.5 8H13M2.2 6.5l1.6-2.5M13.8 9.5L12.2 12" fill="none" stroke="{c}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = c
        ),
        // Ruby faceted gem
        FileIconKind::Ruby => format!(
            concat!(
                r#"<polygon points="4.5,2.2 11.5,2.2 14.5,6 8,14.2 1.5,6" fill="{c}"/>"#,
                r#"<polyline points="1.5,6 14.5,6" fill="none" stroke="{inv}" stroke-width="0.9" opacity="0.55"/>"#,
                r#"<polyline points="4.5,2.2 5.6,6 8,14.2 10.4,6 11.5,2.2" fill="none" stroke="{inv}" stroke-width="0.9" opacity="0.55"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // PHP oval with <>
        FileIconKind::Php => format!(
            concat!(
                r#"<ellipse cx="8" cy="8" rx="6.8" ry="4.6" fill="{c}"/>"#,
                r#"<path d="M6.2 6.2L4.4 8l1.8 1.8M9.8 6.2L11.6 8l-1.8 1.8" fill="none" stroke="{inv}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // C# hexagon badge
        FileIconKind::CSharp => format!(
            concat!(
                r#"<polygon points="8,1.2 14,4.6 14,11.4 8,14.8 2,11.4 2,4.6" fill="{c}"/>"#,
                r#"<path d="M8.1 6.3a2.3 2.3 0 1 0 0 3.4" fill="none" stroke="{inv}" stroke-width="1.45" stroke-linecap="round"/>"#,
                r#"<path d="M10.1 6.2l-.4 3.6M11.8 6.2l-.4 3.6M9.1 7.3h3.2M8.9 8.7h3.2" stroke="{inv}" stroke-width="1.05" stroke-linecap="round"/>"#,
            ),
            c = c,
            inv = inv
        ),
        // HTML / Vue / Svelte angle brackets </>
        FileIconKind::Html => format!(
            r#"<path d="M5.2 4.2L1.6 8l3.6 3.8M10.8 4.2L14.4 8l-3.6 3.8M9.1 3.3L6.9 12.7" fill="none" stroke="{c}" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = c
        ),
        // CSS / SCSS crisp hash emblem
        FileIconKind::Css => format!(
            r#"<path d="M6.1 2.2L4.6 13.8M11.4 2.2L9.9 13.8M2.5 5.8h11M2 10.2h11" fill="none" stroke="{c}" stroke-width="1.65" stroke-linecap="round"/>"#,
            c = c
        ),
        // Shell / Dockerfile / Makefile terminal >_
        FileIconKind::Shell => format!(
            concat!(
                r#"<rect x="1.5" y="2.2" width="13" height="11.6" rx="2.2" fill="none" stroke="{c}" stroke-width="1.5"/>"#,
                r#"<path d="M4.4 6l2.4 2-2.4 2M8.2 10.2h3.4" fill="none" stroke="{c}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
            ),
            c = c
        ),
        // JSON curly braces { }
        FileIconKind::Json => format!(
            r#"<path d="M5.6 2.5C4.2 2.5 3.8 3.2 3.8 4.4v1.7c0 1-.4 1.6-1.3 1.9.9.3 1.3.9 1.3 1.9v1.7c0 1.2.4 1.9 1.8 1.9M10.4 2.5c1.4 0 1.8.7 1.8 1.9v1.7c0 1 .4 1.6 1.3 1.9-.9.3-1.3.9-1.3 1.9v1.7c0 1.2-.4 1.9-1.8 1.9" fill="none" stroke="{c}" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = c
        ),
        // TOML / YAML / XML config sliders
        FileIconKind::Config => format!(
            concat!(
                r#"<path d="M2.2 4.5h11.6M2.2 8h11.6M2.2 11.5h11.6" stroke="{c}" stroke-width="1.5" stroke-linecap="round"/>"#,
                r#"<circle cx="5.5" cy="4.5" r="1.7" fill="{c}"/>"#,
                r#"<circle cx="10.8" cy="8" r="1.7" fill="{c}"/>"#,
                r#"<circle cx="6.8" cy="11.5" r="1.7" fill="{c}"/>"#,
            ),
            c = c
        ),
        // SQL / DB cylinder
        FileIconKind::Sql => format!(
            concat!(
                r#"<ellipse cx="8" cy="3.8" rx="5.2" ry="2" fill="none" stroke="{c}" stroke-width="1.5"/>"#,
                r#"<path d="M2.8 3.8v8.4c0 1.1 2.3 2 5.2 2s5.2-.9 5.2-2V3.8" fill="none" stroke="{c}" stroke-width="1.5"/>"#,
                r#"<path d="M2.8 8c0 1.1 2.3 2 5.2 2s5.2-.9 5.2-2" fill="none" stroke="{c}" stroke-width="1.4"/>"#,
            ),
            c = c
        ),
        // Markdown M↓ document box
        FileIconKind::Markdown => format!(
            concat!(
                r#"<rect x="1.3" y="2.6" width="13.4" height="10.8" rx="2" fill="none" stroke="{c}" stroke-width="1.45"/>"#,
                r#"<path d="M3.7 10.6V5.6l2 2.5 2-2.5v5" fill="none" stroke="{c}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#,
                r#"<path d="M11.3 5.6v4.6M9.7 8.8l1.6 1.7 1.6-1.7" fill="none" stroke="{c}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#,
            ),
            c = c
        ),
        // Image frame
        FileIconKind::Image => format!(
            concat!(
                r#"<rect x="1.8" y="2.4" width="12.4" height="11.2" rx="2" fill="none" stroke="{c}" stroke-width="1.45"/>"#,
                r#"<circle cx="5.5" cy="5.8" r="1.2" fill="{c}"/>"#,
                r#"<path d="M2.6 12l3.2-3.4 2.3 2.2 2.4-2.8 2.9 4" fill="none" stroke="{c}" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>"#,
            ),
            c = c
        ),
        // Lockfile / .env padlock
        FileIconKind::Lock => format!(
            concat!(
                r#"<rect x="3.2" y="7.2" width="9.6" height="6.8" rx="1.6" fill="none" stroke="{c}" stroke-width="1.5"/>"#,
                r#"<path d="M5.4 7.2V5.3a2.6 2.6 0 0 1 5.2 0v1.9" fill="none" stroke="{c}" stroke-width="1.5"/>"#,
            ),
            c = c
        ),
        // Archive box
        FileIconKind::Archive => format!(
            concat!(
                r#"<rect x="2" y="2.4" width="12" height="3.2" rx="1" fill="none" stroke="{c}" stroke-width="1.45"/>"#,
                r#"<path d="M3.2 5.6v7.4c0 .7.5 1.2 1.2 1.2h7.2c.7 0 1.2-.5 1.2-1.2V5.6M6.5 9.2h3" fill="none" stroke="{c}" stroke-width="1.45" stroke-linecap="round"/>"#,
            ),
            c = c
        ),
        // Directory folder
        FileIconKind::Directory => format!(
            r#"<path d="M1.8 4.2c0-1 .8-1.7 1.7-1.7h3.1l1.5 1.6h4.4c1 0 1.7.8 1.7 1.7v6.6c0 1-.8 1.7-1.7 1.7h-9c-1 0-1.7-.8-1.7-1.7V4.2z" fill="{c}" fill-opacity="0.22" stroke="{c}" stroke-width="1.45" stroke-linejoin="round"/>"#,
            c = c
        ),
        // Generic document
        FileIconKind::Generic => format!(
            concat!(
                r#"<path d="M3.5 1.8h5.8l3.2 3.2v9.2c0 .6-.5 1-1.1 1H4.6c-.6 0-1.1-.4-1.1-1V2.8c0-.6.5-1 1-1z" fill="none" stroke="{c}" stroke-width="1.45" stroke-linejoin="round"/>"#,
                r#"<path d="M9.1 1.8v3.4h3.4M5.6 8.3h4.8M5.6 11h3.4" fill="none" stroke="{c}" stroke-width="1.35" stroke-linecap="round"/>"#,
            ),
            c = c
        ),
    }
}

type IconImageCache = Mutex<HashMap<(FileIconKind, bool), Arc<Image>>>;

/// Returns a cached SVG [`Image`] for UI rows (`16×16` square viewBox).
#[must_use]
pub fn ui_file_icon_image(kind: FileIconKind, dark: bool) -> Arc<Image> {
    static CACHE: OnceLock<IconImageCache> = OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((kind, dark))
        .or_insert_with(|| {
            let inner = svg_inner_for_kind(kind, dark);
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">{inner}</svg>"#
            );
            Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
        })
        .clone()
}

/// Resolves an internal `qioqio-icon://<key>` URI inside Markdown into a cached inline SVG
/// [`Image`] with built-in right breathing padding (`19×16` viewBox -> `17×14` logical px) so
/// inline file links need no extra space character before the filename.
#[must_use]
pub fn resolve_markdown_icon_image(uri: &str, dark: bool) -> Option<Arc<Image>> {
    let key = uri.strip_prefix(QIOQIO_ICON_SCHEME)?;
    let kind = FileIconKind::from_key(key)?;
    static CACHE: OnceLock<IconImageCache> = OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(
        guard
            .entry((kind, dark))
            .or_insert_with(|| {
                let inner = svg_inner_for_kind(kind, dark);
                let svg = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="17" height="14" viewBox="0 0 19 16"><g transform="translate(0,0.4) scale(0.94)">{inner}</g></svg>"#
                );
                Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
            })
            .clone(),
    )
}

/// Resolves a semantic file icon metadata spec (kind, fallback Lucide icon, and accent color).
#[must_use]
pub fn file_type_icon_spec(path: &str, palette: &DesktopPalette) -> FileTypeIconSpec {
    let kind = file_icon_kind_for_path(path);
    let (_, hex) = kind_hex_color(kind, palette.is_dark);
    let color: Hsla = match kind {
        FileIconKind::Lock | FileIconKind::Archive | FileIconKind::Generic => palette.text_muted,
        _ => rgb(hex).into(),
    };
    let icon = match kind {
        FileIconKind::Lock => LucideIcon::FileLock,
        FileIconKind::Shell => LucideIcon::FileTerminal,
        FileIconKind::Json | FileIconKind::Config => LucideIcon::FileBraces,
        FileIconKind::Sql => LucideIcon::FileSpreadsheet,
        FileIconKind::Markdown => LucideIcon::FileText,
        FileIconKind::Image => LucideIcon::FileImage,
        FileIconKind::Archive => LucideIcon::FileArchive,
        FileIconKind::Directory => LucideIcon::Folder,
        FileIconKind::Generic => LucideIcon::File,
        _ => LucideIcon::FileCode,
    };
    FileTypeIconSpec { kind, icon, color }
}

/// Renders a crisp, non-shrinking language-specific file-type SVG icon for `path`.
#[must_use]
pub fn render_file_type_icon(path: &str, size: Pixels, palette: &DesktopPalette) -> AnyElement {
    let kind = file_icon_kind_for_path(path);
    let image = ui_file_icon_image(kind, palette.is_dark);
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(img(image).size(size).object_fit(ObjectFit::Contain))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_distinct_language_icons_and_markdown_svg_uris() {
        let light = DesktopPalette::classic_light();
        let sol = file_type_icon_spec("audit_0xEE/src/SwapCall.sol:148-160", &light);
        assert_eq!(sol.kind, FileIconKind::Solidity);
        assert_eq!(sol.kind.key(), "sol");

        let rs = file_type_icon_spec("crates/core/src/engine.rs:70-120", &light);
        assert_eq!(rs.kind, FileIconKind::Rust);
        assert_ne!(rs.color, sol.color);

        let tsx = file_type_icon_spec("DiffPanel.tsx", &light);
        assert_eq!(tsx.kind, FileIconKind::TypeScript);
        assert_ne!(tsx.color, rs.color);

        let toml = file_type_icon_spec("profiles/scenarios/software-dev.toml", &light);
        assert_eq!(toml.kind, FileIconKind::Config);

        let sh = file_type_icon_spec("scripts/entrypoint.sh", &light);
        assert_eq!(sh.kind, FileIconKind::Shell);

        let lock = file_type_icon_spec("Cargo.lock", &light);
        assert_eq!(lock.kind, FileIconKind::Lock);

        assert!(resolve_markdown_icon_image("qioqio-icon://sol", false).is_some());
        assert!(resolve_markdown_icon_image("qioqio-icon://dir", true).is_some());
        assert!(resolve_markdown_icon_image("https://example.com/a.png", false).is_none());
    }
}
