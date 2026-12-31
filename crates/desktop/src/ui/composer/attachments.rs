use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledImage as _, div, img,
    px,
};

use crate::domain::{ContextChip, ContextChipKind};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;

const MAX_TEXT_PREVIEW_BYTES: usize = 64 * 1024;
const MAX_TEXT_PREVIEW_LINES: usize = 400;
const MAX_DIR_PREVIEW_ENTRIES: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentPreviewData {
    Image {
        path: PathBuf,
        ext: String,
        size_bytes: u64,
        dimensions: Option<(u32, u32)>,
    },
    Text {
        path: PathBuf,
        ext: String,
        content: String,
        truncated: bool,
        line_count: usize,
        size_bytes: u64,
    },
    Directory {
        path: PathBuf,
        entries: Vec<(String, bool)>,
        total_count: usize,
    },
    Binary {
        path: PathBuf,
        ext: String,
        size_bytes: u64,
    },
    Missing {
        display_path: String,
    },
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn resolve_single_attachment_path(raw: &str, project_root: Option<&str>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = expand_tilde(trimmed);
    if direct.is_absolute() && direct.exists() {
        return Some(direct);
    }
    if let Some(root) = project_root {
        let joined = expand_tilde(root).join(trimmed);
        if joined.exists() {
            return Some(joined);
        }
    }
    if direct.exists() {
        return Some(direct);
    }
    None
}

/// Resolves an attachment path from `chip.detail` (supporting absolute paths, `~/` home paths,
/// paths relative to the active project root, and `| path: <local_path>` asset handles).
pub(crate) fn resolve_attachment_path(detail: &str, project_root: Option<&str>) -> Option<PathBuf> {
    if let Some(resolved) = resolve_single_attachment_path(detail, project_root) {
        return Some(resolved);
    }
    if let Some((_, path_part)) = detail.rsplit_once("| path:") {
        let candidate = path_part.trim();
        if !candidate.is_empty() && candidate != "none" {
            return resolve_single_attachment_path(candidate, project_root);
        }
    }
    None
}

pub(crate) fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn attachment_icon_for_path(path: Option<&Path>, chip: &ContextChip) -> LucideIcon {
    if chip.is_image() {
        return LucideIcon::FileImage;
    }
    if path.is_some_and(Path::is_dir) {
        return LucideIcon::Folder;
    }
    match chip.kind {
        ContextChipKind::Skill => return LucideIcon::Sparkles,
        ContextChipKind::PullRequest => return LucideIcon::GitPullRequest,
        ContextChipKind::Image => return LucideIcon::FileImage,
        ContextChipKind::Asset => return LucideIcon::Layers,
        ContextChipKind::WebPage => return LucideIcon::Globe,
        _ => {}
    }
    let ext = path
        .and_then(|p| p.extension())
        .or_else(|| Path::new(&chip.label).extension())
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cc" | "cpp" | "h" | "hpp"
        | "java" | "kt" | "swift" | "sh" | "bash" | "zsh" | "sql" | "html" | "css" | "scss"
        | "json" | "toml" | "yaml" | "yml" | "xml" | "sol" => LucideIcon::FileCode,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => LucideIcon::FileArchive,
        "md" | "txt" | "log" | "csv" | "pdf" | "doc" | "docx" => LucideIcon::FileText,
        _ => LucideIcon::File,
    }
}

/// Zero-dependency image header sniffer for PNG, GIF, BMP, WebP, and JPEG dimensions,
/// cached by `(path, mtime, len)` so GPUI repaints avoid per-frame 64KB disk reads.
pub(crate) fn sniff_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    type DimCacheEntry = (Option<SystemTime>, u64, Option<(u32, u32)>);
    static DIM_CACHE: OnceLock<Mutex<HashMap<PathBuf, DimCacheEntry>>> = OnceLock::new();

    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok();
    let len = meta.len();
    let cache = DIM_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(&(cached_mtime, cached_len, cached_dims)) = guard.get(path)
        && cached_mtime == mtime
        && cached_len == len
    {
        return cached_dims;
    }

    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let dims = sniff_image_dimensions_from_bytes(&buf);

    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 512 {
            guard.clear();
        }
        guard.insert(path.to_path_buf(), (mtime, len, dims));
    }
    dims
}

fn sniff_image_dimensions_from_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + IHDR width/height at offsets 16..24
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    // GIF: GIF87a / GIF89a, little-endian u16 at 6..10
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (w > 0 && h > 0).then_some((w, h));
    }
    // BMP: "BM", DIB header i32 width/height at 18..26
    if bytes.len() >= 26 && &bytes[..2] == b"BM" {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        return (w > 0 && h > 0).then_some((w, h));
    }
    // WebP: RIFF....WEBP
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" if bytes.len() >= 30 => {
                let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
                let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
                return Some((w, h));
            }
            b"VP8L" if bytes.len() >= 25 => {
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                let w = (bits & 0x3FFF) + 1;
                let h = ((bits >> 14) & 0x3FFF) + 1;
                return Some((w, h));
            }
            b"VP8 " if bytes.len() >= 30 => {
                let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
                let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            _ => {}
        }
    }
    // JPEG: SOI (0xFF 0xD8) followed by marker segments until SOF0/SOF1/SOF2
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2;
        while i + 4 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            // Standalone markers without length
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(marker, 0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB)
                && seg_len >= 7
            {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += seg_len;
        }
    }
    None
}

pub(crate) fn load_attachment_preview_data(
    chip: &ContextChip,
    project_root: Option<&str>,
) -> AttachmentPreviewData {
    let Some(path) = resolve_attachment_path(&chip.detail, project_root) else {
        let display_path = if chip.detail.trim().is_empty() {
            chip.label.clone()
        } else {
            chip.detail.clone()
        };
        return AttachmentPreviewData::Missing { display_path };
    };

    load_local_preview(path)
}

/// Shared bounded reader for both document surfaces. An extension or chip label
/// alone is not enough to classify arbitrary bytes as a displayable image.
pub(crate) fn load_local_preview(path: PathBuf) -> AttachmentPreviewData {
    load_local_preview_for_line(path, None)
}

/// Loads a bounded local preview; when an explicit target line exceeds the default 400-line
/// preview cap, expands the read window (up to 4,000 lines / 512 KiB) so deep line-range jumps
/// render and highlight cleanly instead of truncating before the target.
pub(crate) fn load_local_preview_for_line(
    path: PathBuf,
    target_end_line: Option<usize>,
) -> AttachmentPreviewData {
    const MAX_TARGETED_PREVIEW_LINES: usize = 4_000;
    const MAX_TARGETED_PREVIEW_BYTES: usize = 512 * 1024;
    let expand_for_line = target_end_line.is_some_and(|end| end > MAX_TEXT_PREVIEW_LINES);
    let max_lines = if expand_for_line {
        target_end_line
            .unwrap_or(MAX_TEXT_PREVIEW_LINES)
            .saturating_add(80)
            .clamp(MAX_TEXT_PREVIEW_LINES, MAX_TARGETED_PREVIEW_LINES)
    } else {
        MAX_TEXT_PREVIEW_LINES
    };
    let max_bytes = if expand_for_line {
        MAX_TARGETED_PREVIEW_BYTES
    } else {
        MAX_TEXT_PREVIEW_BYTES
    };
    if path.is_dir() {
        let mut entries = Vec::new();
        if let Ok(read_dir) = fs::read_dir(&path) {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                entries.push((name, is_dir));
            }
        }
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let total_count = entries.len();
        entries.truncate(MAX_DIR_PREVIEW_ENTRIES);
        return AttachmentPreviewData::Directory {
            path,
            entries,
            total_count,
        };
    }

    let missing = || AttachmentPreviewData::Missing { display_path: path.display().to_string() };
    let Ok(meta) = fs::metadata(&path) else { return missing(); };
    if !meta.is_file() { return missing(); }
    let size_bytes = meta.len();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let Ok(file) = File::open(&path) else { return missing(); };
    let mut raw = Vec::with_capacity((max_bytes + 1).min(size_bytes as usize));
    if file.take((max_bytes + 1) as u64).read_to_end(&mut raw).is_err() {
        return missing();
    }
    let truncated_by_bytes = raw.len() > max_bytes;
    raw.truncate(max_bytes);
    if let Some((w, h)) = sniff_image_dimensions_from_bytes(&raw) {
        if size_bytes <= 32 * 1024 * 1024 && u64::from(w) * u64::from(h) <= 40_000_000 {
            return AttachmentPreviewData::Image {
                path, ext, size_bytes, dimensions: Some((w, h)),
            };
        }
        return AttachmentPreviewData::Binary { path, ext, size_bytes };
    }
    if raw.iter().any(|&byte| matches!(byte, 0..=8 | 14..=31 | 127)) || raw.starts_with(b"%PDF-") {
        return AttachmentPreviewData::Binary {
            path,
            ext,
            size_bytes,
        };
    }

    // When truncated at the byte boundary, trim up to 3 trailing incomplete UTF-8 continuation bytes.
    let valid_slice = match std::str::from_utf8(&raw) {
        Ok(s) => s,
        Err(err) if truncated_by_bytes && err.error_len().is_none() => {
            std::str::from_utf8(&raw[..err.valid_up_to()]).unwrap_or("")
        }
        Err(_) => {
            return AttachmentPreviewData::Binary {
                path,
                ext,
                size_bytes,
            };
        }
    };

    let all_lines: Vec<&str> = valid_slice.lines().collect();
    let truncated_by_lines = all_lines.len() > max_lines;
    let preview_lines = if truncated_by_lines {
        all_lines[..max_lines].join("\n")
    } else {
        valid_slice.to_string()
    };
    let line_count = all_lines.len();

    AttachmentPreviewData::Text {
        path,
        ext,
        content: preview_lines,
        truncated: truncated_by_bytes || truncated_by_lines,
        line_count,
        size_bytes,
    }
}

pub(super) fn render_composer_attachments(
    app_state: &Entity<AppState>,
    chips: Vec<ContextChip>,
    project_root: Option<String>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    h_flex()
        .id("cmp-attachments-strip")
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(chips.into_iter().map(|chip| {
            let resolved = resolve_attachment_path(&chip.detail, project_root.as_deref());
            if chip.is_image() {
                render_composer_image_card(app_state, chip, resolved, palette, locale)
                    .into_any_element()
            } else if matches!(chip.kind, ContextChipKind::File) {
                render_composer_file_card(app_state, chip, resolved, palette, locale)
                    .into_any_element()
            } else {
                render_composer_meta_pill(app_state, chip, resolved, palette, locale)
                    .into_any_element()
            }
        }))
}

pub(crate) fn format_image_hover_tooltip(
    chip: &ContextChip,
    resolved_path: Option<&Path>,
) -> String {
    let mut lines = vec![chip.label.clone()];
    if let Some(path) = resolved_path {
        let mut meta = Vec::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && !ext.is_empty()
        {
            meta.push(ext.to_ascii_uppercase());
        }
        if let Some((w, h)) = sniff_image_dimensions(path) {
            meta.push(format!("{w}×{h}"));
        }
        if let Ok(m) = fs::metadata(path) {
            meta.push(format_file_size(m.len()));
        }
        if !meta.is_empty() {
            lines.push(meta.join(" · "));
        }
        lines.push(path.display().to_string());
    } else if !chip.detail.trim().is_empty() && chip.detail != chip.label {
        lines.push(chip.detail.clone());
    }
    lines.join("\n")
}

fn render_composer_image_card(
    app_state: &Entity<AppState>,
    chip: ContextChip,
    resolved_path: Option<PathBuf>,
    palette: &DesktopPalette,
    _locale: Locale,
) -> impl IntoElement {
    let cid = chip.id.clone();
    let cid_rm = chip.id.clone();
    let chip_for_preview = chip.clone();
    let st_preview = app_state.clone();
    let st_rm = app_state.clone();
    let tip_text = format_image_hover_tooltip(&chip, resolved_path.as_deref());
    let fallback_bg = palette.bg_surface_elevated;
    let fallback_fg = palette.text_muted;
    let icon_sz = palette.icon(20.0);

    let thumb_el: AnyElement = if let Some(path) = resolved_path {
        img(path)
            .size(px(60.0))
            .aspect_square()
            .rounded_lg()
            .object_fit(ObjectFit::Cover)
            .with_fallback(move || {
                div()
                    .size(px(60.0))
                    .rounded_lg()
                    .bg(fallback_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(LucideIcon::FileImage).size(icon_sz).text_color(fallback_fg))
                    .into_any_element()
            })
            .into_any_element()
    } else {
        div()
            .size(px(60.0))
            .rounded_lg()
            .bg(fallback_bg)
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(LucideIcon::FileImage).size(icon_sz).text_color(fallback_fg))
            .into_any_element()
    };

    div()
        .id(ElementId::Name(format!("cmp-att-{cid}").into()))
        .relative()
        .size(px(62.0))
        .flex_shrink_0()
        .overflow_hidden()
        .rounded_lg()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border)
        .hover(|s| s.border_color(palette.accent))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            let target = chip_for_preview.clone();
            let rm_id = target.id.clone();
            st_preview.update(cx, |s, cx| {
                s.store.open_attachment_preview(target, Some(rm_id));
                cx.notify();
            });
        })
        .child(thumb_el)
        // Subtle floating remove button in the top-right corner
        .child(
            div()
                .id(ElementId::Name(format!("chip-rm-{cid_rm}").into()))
                .absolute()
                .top(px(3.0))
                .right(px(3.0))
                .size(px(18.0))
                .rounded_full()
                .bg(palette.lightbox_scrim())
                .hover(|s| s.bg(palette.modal_scrim()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let id = cid_rm.clone();
                    st_rm.update(cx, |s, cx| {
                        s.store.remove_composer_chip(&id);
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .child(
                    Icon::new(LucideIcon::X)
                        .size(px(10.0))
                        .text_color(if palette.is_dark {
                            palette.text_primary
                        } else {
                            palette.on_accent
                        }),
                )
                .test_support(),
        )
        .test_support()
}

fn render_composer_file_card(
    app_state: &Entity<AppState>,
    chip: ContextChip,
    resolved_path: Option<PathBuf>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let cid = chip.id.clone();
    let cid_rm = chip.id.clone();
    let chip_for_preview = chip.clone();
    let st_preview = app_state.clone();
    let st_rm = app_state.clone();
    let icon = if resolved_path.as_deref().is_some_and(Path::is_dir) {
        Icon::new(LucideIcon::Folder)
            .size(palette.controls.icon_sm)
            .text_color(palette.text_secondary)
            .into_any_element()
    } else {
        crate::ui::file_icons::render_file_type_icon(&chip.label, palette.controls.icon_sm, palette)
    };

    let subtitle = if let Some(ref p) = resolved_path {
        if p.is_dir() {
            tr(locale, "Folder", "文件夹").to_string()
        } else if let Ok(meta) = fs::metadata(p) {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_uppercase)
                .unwrap_or_default();
            if ext.is_empty() {
                format_file_size(meta.len())
            } else {
                format!("{ext} · {}", format_file_size(meta.len()))
            }
        } else {
            tr(locale, "File", "文件").to_string()
        }
    } else if !chip.detail.is_empty() {
        chip.detail.clone()
    } else {
        tr(locale, "Attachment", "附件").to_string()
    };

    let tip_text = match locale {
        Locale::ZhCn => format!("{} · {subtitle} · 点击预览", chip.label),
        Locale::EnUs => format!("{} · {subtitle} · Click to preview", chip.label),
    };

    h_flex()
        .id(ElementId::Name(format!("cmp-att-{cid}").into()))
        .h(palette.controls.default_h)
        .max_w(px(220.0))
        .pl_2()
        .pr_1()
        .gap_1()
        .items_center()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_sidebar)
        .border_1()
        .border_color(palette.border_subtle)
        .hover(|s| s.bg(palette.bg_row_hover).border_color(palette.border))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            let target = chip_for_preview.clone();
            let rm_id = target.id.clone();
            st_preview.update(cx, |s, cx| {
                s.store.open_attachment_preview(target, Some(rm_id));
                cx.notify();
            });
        })
        .child(icon)
        .child(
            crate::ui::controls::inline_label(chip.label, palette.fonts.xs, palette)
                .min_w_0()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .truncate(),
        )
        .child(
            div()
                .id(ElementId::Name(format!("chip-rm-{cid_rm}").into()))
                .size(px(20.0))
                .flex_shrink_0()
                .rounded(palette.controls.radius_sm)
                .hover(|s| s.bg(palette.border))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let id = cid_rm.clone();
                    st_rm.update(cx, |s, cx| {
                        s.store.remove_composer_chip(&id);
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .child(
                    Icon::new(LucideIcon::X)
                        .size(palette.icon(11.0))
                        .text_color(palette.text_muted),
                )
                .test_support(),
        )
        .test_support()
}

fn render_composer_meta_pill(
    app_state: &Entity<AppState>,
    chip: ContextChip,
    resolved_path: Option<PathBuf>,
    palette: &DesktopPalette,
    _locale: Locale,
) -> impl IntoElement {
    let cid = chip.id.clone();
    let cid_rm = chip.id.clone();
    let is_web = chip.kind == ContextChipKind::WebPage
        && crate::domain::validate_web_url(&chip.detail).is_ok();
    let can_preview = resolved_path.is_some();
    let chip_for_preview = chip.clone();
    let web_url = chip.detail.clone();
    let tip_web = if is_web {
        Some(chip.detail.clone())
    } else {
        None
    };
    let st_preview = app_state.clone();
    let st_web = app_state.clone();
    let st_rm = app_state.clone();
    let icon = attachment_icon_for_path(resolved_path.as_deref(), &chip);

    h_flex()
        .id(ElementId::Name(format!("cmp-att-{cid}").into()))
        .items_center()
        .max_w(px(260.0))
        .gap_1()
        .px_2()
        .py(px(3.0))
        .rounded_md()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border)
        .when_some(tip_web, |el, tip| {
            el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .when(is_web, |el| {
            el.cursor_pointer()
                .hover(|s| s.border_color(palette.accent))
                .on_click(move |_, _, cx| {
                    st_web.update(cx, |s, cx| {
                        let _ = s.store.open_web_url(
                            &web_url,
                            crate::domain::OpenWebTabMode::ReuseMatchingUrl,
                        );
                        cx.notify();
                    });
                })
        })
        .when(!is_web && can_preview, |el| {
            el.cursor_pointer()
                .hover(|s| s.border_color(palette.accent))
                .on_click(move |_, _, cx| {
                    let target = chip_for_preview.clone();
                    let rm_id = target.id.clone();
                    st_preview.update(cx, |s, cx| {
                        s.store.open_attachment_preview(target, Some(rm_id));
                        cx.notify();
                    });
                })
        })
        .child(Icon::new(icon).size(palette.icon(11.5)).text_color(palette.accent))
        .child(
            crate::ui::controls::inline_label(chip.label, palette.fs(11.0), palette)
                .min_w_0()
                .truncate()
                .text_color(palette.accent),
        )
        .child(
            div()
                .id(ElementId::Name(format!("chip-rm-{cid_rm}").into()))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let id = cid_rm.clone();
                    st_rm.update(cx, |s, cx| {
                        s.store.remove_composer_chip(&id);
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .child(
                    Icon::new(LucideIcon::X)
                        .size(palette.icon(10.0))
                        .text_color(palette.text_muted),
                )
                .test_support(),
        )
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::is_image_path;

    #[test]
    fn detects_image_extensions_case_insensitively() {
        assert!(is_image_path("/tmp/photo.PNG"));
        assert!(is_image_path("diagram.webp"));
        assert!(is_image_path("assets/logo.svg"));
        assert!(is_image_path("capture.jpeg"));
        assert!(!is_image_path("src/main.rs"));
        assert!(!is_image_path("report.pdf"));
        assert!(!is_image_path("Makefile"));
    }

    #[test]
    fn sniffs_png_and_gif_dimensions_from_headers() {
        let mut png = vec![0u8; 24];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[16..20].copy_from_slice(&1280u32.to_be_bytes());
        png[20..24].copy_from_slice(&720u32.to_be_bytes());
        assert_eq!(sniff_image_dimensions_from_bytes(&png), Some((1280, 720)));

        let mut gif = vec![0u8; 10];
        gif[..6].copy_from_slice(b"GIF89a");
        gif[6..8].copy_from_slice(&320u16.to_le_bytes());
        gif[8..10].copy_from_slice(&240u16.to_le_bytes());
        assert_eq!(sniff_image_dimensions_from_bytes(&gif), Some((320, 240)));
    }

    #[test]
    fn formats_file_sizes_and_loads_preview_variants() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(3 * 1024 * 1024), "3.0 MB");

        let dir = tempfile::tempdir().expect("tempdir");

        // 1. Image file
        let img_path = dir.path().join("shot.png");
        let mut png = vec![0u8; 24];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[16..20].copy_from_slice(&640u32.to_be_bytes());
        png[20..24].copy_from_slice(&480u32.to_be_bytes());
        fs::write(&img_path, &png).expect("write png");
        let img_chip = ContextChip {
            id: "c1".into(),
            kind: ContextChipKind::Image,
            label: "shot.png".into(),
            detail: img_path.display().to_string(),
        };
        match load_attachment_preview_data(&img_chip, None) {
            AttachmentPreviewData::Image {
                dimensions,
                size_bytes,
                ..
            } => {
                assert_eq!(dimensions, Some((640, 480)));
                assert_eq!(size_bytes, 24);
            }
            other => panic!("expected Image preview, got {other:?}"),
        }

        // 2. UTF-8 text/code file
        let rs_path = dir.path().join("demo.rs");
        fs::write(&rs_path, "fn main() {\n    println!(\"hi\");\n}\n").expect("write rs");
        let rs_chip = ContextChip {
            id: "c2".into(),
            kind: ContextChipKind::File,
            label: "demo.rs".into(),
            detail: rs_path.display().to_string(),
        };
        match load_attachment_preview_data(&rs_chip, None) {
            AttachmentPreviewData::Text {
                ext,
                content,
                truncated,
                line_count,
                ..
            } => {
                assert_eq!(ext, "rs");
                assert!(content.contains("fn main()"));
                assert!(!truncated);
                assert_eq!(line_count, 3);
            }
            other => panic!("expected Text preview, got {other:?}"),
        }

        // 3. Binary file
        let bin_path = dir.path().join("blob.bin");
        fs::write(&bin_path, [0x7F, b'E', b'L', b'F', 0x00, 0x01]).expect("write bin");
        let bin_chip = ContextChip {
            id: "c3".into(),
            kind: ContextChipKind::File,
            label: "blob.bin".into(),
            detail: bin_path.display().to_string(),
        };
        assert!(matches!(
            load_attachment_preview_data(&bin_chip, None),
            AttachmentPreviewData::Binary { .. }
        ));

        // 4. Directory
        let dir_chip = ContextChip {
            id: "c4".into(),
            kind: ContextChipKind::File,
            label: "tmp".into(),
            detail: dir.path().display().to_string(),
        };
        match load_attachment_preview_data(&dir_chip, None) {
            AttachmentPreviewData::Directory { total_count, .. } => {
                assert_eq!(total_count, 3);
            }
            other => panic!("expected Directory preview, got {other:?}"),
        }

        // 5. Missing file
        let missing_chip = ContextChip {
            id: "c5".into(),
            kind: ContextChipKind::File,
            label: "gone.txt".into(),
            detail: dir.path().join("gone.txt").display().to_string(),
        };
        assert!(matches!(
            load_attachment_preview_data(&missing_chip, None),
            AttachmentPreviewData::Missing { .. }
        ));

        // 6. Asset chip icon and structured `| path: ...` resolution
        let asset_chip = ContextChip {
            id: "c6".into(),
            kind: ContextChipKind::Asset,
            label: "demo.rs".into(),
            detail: format!("session | snippet | a-1 | path: {}", rs_path.display()),
        };
        let resolved_asset = resolve_attachment_path(&asset_chip.detail, None);
        assert_eq!(resolved_asset.as_deref(), Some(rs_path.as_path()));
        assert_eq!(
            attachment_icon_for_path(resolved_asset.as_deref(), &asset_chip),
            LucideIcon::Layers
        );
        assert_eq!(
            resolve_attachment_path("global | note | a-2 | path: none", None),
            None
        );
    }
}
