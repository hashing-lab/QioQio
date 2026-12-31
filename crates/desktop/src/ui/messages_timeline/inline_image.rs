//! Native GPUI inline image & screenshot cards for Assistant turns, Markdown blocks,
//! and the Room Member Inspector.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledImage as _, div, img,
    px,
};
use serde_json::Value;

use crate::domain::{ContextChip, ContextChipKind, ToolStatus, WorkLogEntry, is_image_path};
use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::composer::attachments::{
    format_file_size, resolve_attachment_path, sniff_image_dimensions,
};
use crate::ui::controls::inline_label;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtractedToolImage {
    pub path: String,
    pub caption: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub mode: Option<String>,
}

/// Decodes `%XX` percent-escapes in a local `file://` URI path without external deps.
fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalizes a Markdown/tool image source (`file://...`, `<...>`, `~/...`, relative path)
/// and resolves it to an existing local file path when available.
pub(crate) fn resolve_inline_image_path(src: &str, project_root: Option<&str>) -> Option<PathBuf> {
    let cleaned = src.trim().trim_start_matches('<').trim_end_matches('>');
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("data:") {
        return None;
    }
    let unprefixed = if let Some(rest) = cleaned.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        percent_decode_path(rest)
    } else {
        cleaned.to_owned()
    };
    let path_only = unprefixed
        .split(['?', '#'])
        .next()
        .unwrap_or(&unprefixed)
        .trim();
    let resolved = resolve_attachment_path(path_only, project_root)?;
    resolved.is_file().then_some(resolved)
}

/// Canonicalizes a path for deduplication (falling back to the raw path if canonicalization fails).
pub(crate) fn canonical_dedup_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Collects all local image paths already referenced in Markdown `![alt](src)` blocks so
/// collapsed tool groups avoid showing a duplicate card for the exact same screenshot.
pub(crate) fn collect_markdown_image_paths(
    markdown: &str,
    project_root: Option<&str>,
) -> HashSet<PathBuf> {
    let mut set = HashSet::new();
    for seg in split_markdown_preserving_tables(markdown) {
        if let MarkdownSegment::Image { src, .. } = seg
            && let Some(resolved) = resolve_inline_image_path(&src, project_root)
        {
            set.insert(canonical_dedup_key(&resolved));
        }
    }
    set
}

/// Extracts an image artifact produced by a completed `screenshot` or image-returning tool call.
pub(crate) fn extract_tool_result_image(entry: &WorkLogEntry) -> Option<ExtractedToolImage> {
    if entry.status == ToolStatus::Failed {
        return None;
    }
    let raw = entry.detail_output.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok().or_else(|| {
        let first_line = raw.lines().next()?.trim();
        serde_json::from_str(first_line).ok()
    })?;
    let path = parsed
        .get("path")
        .or_else(|| parsed.get("image_path"))
        .or_else(|| parsed.get("file_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let is_image_mime = parsed
        .get("mime_type")
        .and_then(Value::as_str)
        .is_some_and(|m| m.to_ascii_lowercase().starts_with("image/"));
    let is_screenshot_tool = entry.title.to_ascii_lowercase().contains("screenshot")
        || parsed.get("image_path").is_some()
        || parsed.get("ok").and_then(Value::as_bool) == Some(true);
    if !is_image_mime && !(is_screenshot_tool && is_image_path(path)) {
        return None;
    }
    let caption = parsed
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let width = parsed
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let height = parsed
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let mode = parsed
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(ExtractedToolImage {
        path: path.to_owned(),
        caption,
        width,
        height,
        mode,
    })
}

/// Computes an explicit aspect-preserving `(width, height)` box so GPUI `img(...)`
/// never collapses to 0px before async image decoding completes.
pub(crate) fn compute_inline_card_size(
    dimensions: Option<(u32, u32)>,
    max_w: f32,
    max_h: f32,
) -> (f32, f32) {
    let Some((iw, ih)) = dimensions.filter(|&(w, h)| w > 0 && h > 0) else {
        return (max_w.min(420.0), max_h.min(260.0));
    };
    let (fw, fh) = (iw as f32, ih as f32);
    let scale = (max_w / fw).min(max_h / fh).min(1.0);
    let w = (fw * scale).clamp(48.0, max_w);
    let h = (fh * scale).clamp(48.0, max_h);
    (w, h)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_inline_image_card(
    app_state: &Entity<AppState>,
    element_id: String,
    alt: &str,
    src: &str,
    project_root: Option<&str>,
    max_w: f32,
    max_h: f32,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let resolved = resolve_inline_image_path(src, project_root);
    let fallback_name = Path::new(src.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(src.trim());
    let display_caption = if !alt.trim().is_empty() {
        alt.trim().to_owned()
    } else if !fallback_name.is_empty() {
        fallback_name.to_owned()
    } else {
        tr(locale, "Image", "图片").to_owned()
    };

    let Some(path) = resolved else {
        return h_flex()
            .id(ElementId::Name(element_id.into()))
            .w_full()
            .min_w_0()
            .max_w(px(max_w))
            .max_w_full()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_xl()
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border_subtle)
            .child(
                Icon::new(LucideIcon::FileImage)
                    .size(palette.icon(15.0))
                    .text_color(palette.text_muted),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(display_caption),
                    )
                    .child(
                        div()
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(format!(
                                "{} · {}",
                                tr(locale, "Image not found", "未找到图片"),
                                src.trim()
                            )),
                    ),
            )
            .test_support()
            .into_any_element();
    };

    let dimensions = sniff_image_dimensions(&path);
    let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let (disp_w, disp_h) = compute_inline_card_size(dimensions, max_w, max_h);
    let mut meta_parts = Vec::new();
    if let Some((w, h)) = dimensions {
        meta_parts.push(format!("{w} × {h}"));
    }
    if size_bytes > 0 {
        meta_parts.push(format_file_size(size_bytes));
    }
    let meta_text = meta_parts.join(" · ");

    let path_str = path.to_string_lossy().into_owned();
    let save_path = path.clone();
    let save_caption = display_caption.clone();
    let save_btn_id = format!("save-asset-img-{element_id}");
    let st_save_asset = app_state.clone();
    let chip = ContextChip {
        id: format!("inline-img-{element_id}"),
        kind: ContextChipKind::Image,
        label: display_caption.clone(),
        detail: path_str,
    };
    let st_preview = app_state.clone();
    let zoom_tip = tr(locale, "Click to view full size", "点击查看大图");
    let fb_bg = palette.bg_canvas;
    let fb_fg = palette.text_muted;
    let fb_sz = palette.icon(24.0);

    v_flex()
        .id(ElementId::Name(element_id.into()))
        .w(px((disp_w + 2.0).min(max_w + 2.0)))
        .max_w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .hover(|s| s.border_color(palette.accent))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(zoom_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            let target = chip.clone();
            st_preview.update(cx, |s, cx| {
                s.store.open_attachment_preview(target, None);
                cx.notify();
            });
        })
        .child(
            div()
                .w(px(disp_w))
                .max_w_full()
                .h(px(disp_h))
                .bg(palette.bg_canvas)
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .child(
                    img(path)
                        .w(px(disp_w))
                        .max_w_full()
                        .h(px(disp_h))
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || {
                            div()
                                .size_full()
                                .bg(fb_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(LucideIcon::FileImage)
                                        .size(fb_sz)
                                        .text_color(fb_fg),
                                )
                                .into_any_element()
                        }),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::FileImage)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted)
                                .flex_shrink_0(),
                        )
                        .child(
                            inline_label(display_caption, palette.fonts.xs, palette)
                                .flex_1()
                                .min_w_0()
                                .text_color(palette.text_secondary)
                                .truncate(),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when(!meta_text.is_empty(), |row| {
                            row.child(
                                div()
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(meta_text),
                            )
                        })
                        .child(
                            h_flex()
                                .id(ElementId::Name(save_btn_id.into()))
                                .cursor_pointer()
                                .size(px(20.0))
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tr(
                                        locale,
                                        "Save image to Assets",
                                        "保存图片到资产",
                                    ))
                                    .build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let p = save_path.clone();
                                    let cap = save_caption.clone();
                                    st_save_asset.update(cx, |s, cx| {
                                        let _ = s.store.save_chat_image_to_assets(&p, &cap);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Layers)
                                        .size(palette.icon(11.0))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            Icon::new(LucideIcon::Maximize2)
                                .size(palette.icon(11.0))
                                .text_color(palette.text_muted),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ToolKind;

    #[test]
    fn extracts_screenshot_tool_result_image_even_with_spill_suffix() {
        let entry = WorkLogEntry {
            id: "call-1".into(),
            kind: ToolKind::Mcp,
            title: "screenshot".into(),
            target: "https://example.com".into(),
            status: ToolStatus::Success,
            duration_ms: 420,
            summary: String::new(),
            detail_output: "{\"ok\":true,\"path\":\"/tmp/shot-1.png\",\"mime_type\":\"image/png\",\"mode\":\"web\",\"width\":1280,\"height\":800,\"caption\":\"Homepage\"}\n\nFull output · /tmp/spill.txt".into(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let extracted = extract_tool_result_image(&entry).expect("extracted image");
        assert_eq!(extracted.path, "/tmp/shot-1.png");
        assert_eq!(extracted.caption.as_deref(), Some("Homepage"));
        assert_eq!(extracted.width, Some(1280));
        assert_eq!(extracted.height, Some(800));
        assert_eq!(extracted.mode.as_deref(), Some("web"));
    }

    #[test]
    fn resolves_file_uri_with_percent_encoded_spaces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("my shot.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
        let uri = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
        let resolved = resolve_inline_image_path(&uri, None).expect("resolved");
        assert_eq!(resolved, file);
    }

    #[test]
    fn computes_bounded_aspect_preserving_card_dimensions() {
        let (w, h) = compute_inline_card_size(Some((1920, 1080)), 560.0, 380.0);
        assert!((w - 560.0).abs() < 0.5);
        assert!((h - 315.0).abs() < 0.5);
        let (tw, th) = compute_inline_card_size(Some((600, 2400)), 560.0, 380.0);
        assert!((th - 380.0).abs() < 0.5);
        assert!((tw - 95.0).abs() < 0.5);
    }
}
