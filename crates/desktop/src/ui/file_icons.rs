//! Semantic file-type icons with restrained, theme-aware language accents.
//!
//! Shared across work-log modified file rows, DiffPanel changed-files list,
//! undo confirmation changed-files list, and the File Tree panel so every file
//! reference carries a crisp, consistent visual cue without neon noise.

use std::path::Path;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{AnyElement, Hsla, IntoElement as _, ParentElement as _, Pixels, Styled as _, div, rgb};

use crate::theme::DesktopPalette;

/// Resolved vector icon + muted theme-aware tint for a file path.
#[derive(Clone, Copy, Debug)]
pub struct FileTypeIconSpec {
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
            .all(|c| c.is_ascii_digit() || c == '-' || c == ',')
    {
        head
    } else {
        trimmed
    }
}

/// Resolves a semantic Lucide file icon and low-saturation accent color for `path`.
#[must_use]
pub fn file_type_icon_spec(path: &str, palette: &DesktopPalette) -> FileTypeIconSpec {
    let clean = strip_path_line_suffix(path);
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

    let dark = palette.is_dark;
    let tint = |light_hex: u32, dark_hex: u32| -> Hsla {
        if dark {
            rgb(dark_hex).into()
        } else {
            rgb(light_hex).into()
        }
    };

    // Special well-known filenames first
    match file_name.as_str() {
        "cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "uv.lock"
        | "poetry.lock" => {
            return FileTypeIconSpec {
                icon: LucideIcon::FileLock,
                color: palette.text_muted,
            };
        }
        "cargo.toml" => {
            return FileTypeIconSpec {
                icon: LucideIcon::FileBraces,
                color: tint(0xB85635, 0xDF8663),
            };
        }
        "dockerfile" | "makefile" | "justfile" | "procfile" => {
            return FileTypeIconSpec {
                icon: LucideIcon::FileTerminal,
                color: tint(0x2F7B5A, 0x6DC098),
            };
        }
        "package.json" | "tsconfig.json" | "biome.json" => {
            return FileTypeIconSpec {
                icon: LucideIcon::FileBraces,
                color: tint(0x9A6B2F, 0xD4A56A),
            };
        }
        _ if file_name.starts_with(".env") => {
            return FileTypeIconSpec {
                icon: LucideIcon::FileLock,
                color: tint(0x9A6B2F, 0xD4A56A),
            };
        }
        _ => {}
    }

    match ext.as_str() {
        // Rust
        "rs" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0xB85635, 0xDF8663),
        },
        // TypeScript
        "ts" | "tsx" | "mts" | "cts" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0x2F6DB2, 0x6DA6E6),
        },
        // JavaScript
        "js" | "jsx" | "mjs" | "cjs" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0xA87A18, 0xDFB452),
        },
        // Python
        "py" | "pyi" | "ipynb" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0x3572A5, 0x6CA6D8),
        },
        // Go
        "go" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0x0B839E, 0x5BC0D6),
        },
        // Systems / JVM / Mobile / Smart Contracts
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "java" | "kt" | "kts" | "swift" | "zig"
        | "sol" | "rb" | "php" | "lua" | "cs" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0x52658C, 0x8CA2CC),
        },
        // Web markup & stylesheets
        "html" | "htm" | "vue" | "svelte" | "astro" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0xBD563C, 0xE2846A),
        },
        "css" | "scss" | "sass" | "less" => FileTypeIconSpec {
            icon: LucideIcon::FileCode,
            color: tint(0x5A63B8, 0x9199E6),
        },
        // Shell & scripts
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => FileTypeIconSpec {
            icon: LucideIcon::FileTerminal,
            color: tint(0x2F7B5A, 0x6DC098),
        },
        // Structured config & data
        "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" => FileTypeIconSpec {
            icon: LucideIcon::FileBraces,
            color: tint(0x74589E, 0xB094D8),
        },
        "json" | "jsonc" | "json5" | "jsonl" | "xml" => FileTypeIconSpec {
            icon: LucideIcon::FileBraces,
            color: tint(0x9A6B2F, 0xD4A56A),
        },
        // Databases & tabular
        "sql" | "csv" | "tsv" | "sqlite" | "db" => FileTypeIconSpec {
            icon: LucideIcon::FileSpreadsheet,
            color: tint(0x367978, 0x72B8B7),
        },
        // Markdown & docs
        "md" | "mdx" | "rst" | "adoc" => FileTypeIconSpec {
            icon: LucideIcon::FileText,
            color: tint(0x4A6B8A, 0x87ABC9),
        },
        "txt" | "log" | "pdf" | "doc" | "docx" => FileTypeIconSpec {
            icon: LucideIcon::FileText,
            color: palette.text_muted,
        },
        // Images & vector assets
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => FileTypeIconSpec {
            icon: LucideIcon::FileImage,
            color: tint(0x965884, 0xCD8FBC),
        },
        // Archives
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => FileTypeIconSpec {
            icon: LucideIcon::FileArchive,
            color: palette.text_muted,
        },
        "lock" => FileTypeIconSpec {
            icon: LucideIcon::FileLock,
            color: palette.text_muted,
        },
        _ => FileTypeIconSpec {
            icon: LucideIcon::File,
            color: palette.text_muted,
        },
    }
}

/// Renders a crisp, non-shrinking semantic file-type icon for `path`.
#[must_use]
pub fn render_file_type_icon(path: &str, size: Pixels, palette: &DesktopPalette) -> AnyElement {
    let spec = file_type_icon_spec(path, palette);
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(spec.icon).size(size).text_color(spec.color))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_semantic_icons_and_strips_line_ranges() {
        let light = DesktopPalette::classic_light();
        let rs = file_type_icon_spec("crates/core/src/engine.rs:70-120", &light);
        assert_eq!(rs.icon, LucideIcon::FileCode);
        assert_ne!(rs.color, light.text_muted);

        let tsx = file_type_icon_spec("DiffPanel.tsx", &light);
        assert_eq!(tsx.icon, LucideIcon::FileCode);
        assert_ne!(tsx.color, rs.color);

        let toml = file_type_icon_spec("profiles/scenarios/software-dev.toml", &light);
        assert_eq!(toml.icon, LucideIcon::FileBraces);

        let sh = file_type_icon_spec("scripts/entrypoint.sh", &light);
        assert_eq!(sh.icon, LucideIcon::FileTerminal);

        let lock = file_type_icon_spec("Cargo.lock", &light);
        assert_eq!(lock.icon, LucideIcon::FileLock);
    }
}
