//! Native pinned right-hand Master-Detail Asset Preview Drawer (`"assets-detail-drawer"`).
//!
//! Renders native images (`gpui_kit::img` + `ObjectFit::Contain` guarded by dimension sniffing),
//! Markdown summaries via `pulldown_cmark` / `infra::markdown`, bounded monospace file/inline
//! excerpts, structured `attrs_json` key/value tables, clickable `AssetLink` relations,
//! `Insert Reference into Chat`, and `Promote` (strictly disabled on `Sensitivity::Secret`).

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use gpui_kit::{ObjectFit, StyledImage as _, img};
use qioqio_assets::{AssetKind, AssetLink, AssetScope, LinkState, Sensitivity};

use super::super::*;
use super::{badge_pill, kind_label, scope_label, storage_mode_label};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::ui::composer::attachments::{format_file_size, sniff_image_dimensions};
use crate::ui::messages_timeline::code_block::render_selectable_markdown_chunk;

const MAX_EXCERPT_BYTES: usize = 16 * 1024;
const MAX_EXCERPT_LINES: usize = 80;

fn read_bounded_text_excerpt(path: &Path) -> Option<(String, bool)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut raw = Vec::with_capacity((MAX_EXCERPT_BYTES + 1).min(meta.len() as usize));
    file.take((MAX_EXCERPT_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    let truncated_bytes = raw.len() > MAX_EXCERPT_BYTES;
    raw.truncate(MAX_EXCERPT_BYTES);
    // Reject binary files cleanly without dumping garbage.
    if raw.iter().any(|&b| matches!(b, 0..=8 | 14..=31 | 127)) || raw.starts_with(b"%PDF-") {
        return None;
    }
    let valid_slice = match std::str::from_utf8(&raw) {
        Ok(s) => s,
        Err(err) if truncated_bytes && err.error_len().is_none() => {
            std::str::from_utf8(&raw[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    let lines: Vec<&str> = valid_slice.lines().collect();
    let truncated_lines = lines.len() > MAX_EXCERPT_LINES;
    let body = if truncated_lines {
        lines[..MAX_EXCERPT_LINES].join("\n")
    } else {
        valid_slice.to_owned()
    };
    Some((body, truncated_bytes || truncated_lines))
}

fn clamp_inline_text(raw: &str) -> (String, bool) {
    let lines: Vec<&str> = raw.lines().collect();
    let truncated_lines = lines.len() > MAX_EXCERPT_LINES;
    let joined = if truncated_lines {
        lines[..MAX_EXCERPT_LINES].join("\n")
    } else {
        raw.to_owned()
    };
    if joined.chars().count() > 4096 {
        let clamped: String = joined.chars().take(4096).collect();
        (format!("{clamped}\n…"), true)
    } else if truncated_lines {
        (format!("{joined}\n…"), true)
    } else {
        (joined, false)
    }
}

fn link_state_colors(state: LinkState, pal: &DesktopPalette) -> (gpui_kit::Hsla, gpui_kit::Hsla) {
    match state {
        LinkState::Verified => (pal.success, pal.success_soft),
        LinkState::Failed => (pal.danger, pal.danger_soft),
        LinkState::Untested => (pal.warning, pal.warning_soft),
        LinkState::Discovered => (pal.accent, pal.accent_soft),
        LinkState::Obsolete => (pal.text_muted, pal.bg_canvas),
    }
}

fn render_link_row(
    app_state: &Entity<AppState>,
    id_prefix: &str,
    link: &AssetLink,
    outbound: bool,
    pal: &DesktopPalette,
) -> AnyElement {
    let target_id = if outbound {
        link.dst_id.clone()
    } else {
        link.src_id.clone()
    };
    let target_click = target_id.clone();
    let st_nav = app_state.clone();
    let (state_fg, state_bg) = link_state_colors(link.state, pal);
    let direction_label = if outbound {
        format!("--({})--> {}", link.rel, target_id)
    } else {
        format!("{} --({})-->", target_id, link.rel)
    };

    v_flex()
        .id(ElementId::Name(format!("{id_prefix}-{}", link.id).into()))
        .w_full()
        .p_2()
        .gap_1()
        .cursor_pointer()
        .rounded_md()
        .bg(pal.bg_canvas)
        .border_1()
        .border_color(pal.border_subtle)
        .hover(|s| s.border_color(pal.accent))
        .on_click(move |_, _, cx| {
            let next_id = target_click.clone();
            st_nav.update(cx, |s, cx| {
                s.store.select_asset(Some(next_id));
                cx.notify();
            });
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.accent)
                        .truncate()
                        .child(direction_label),
                )
                .child(badge_pill(link.state.as_str(), state_fg, state_bg, pal)),
        )
        .when(!link.note.trim().is_empty(), |col| {
            col.child(
                div()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(link.note.clone()),
            )
        })
        .test_support()
        .into_any_element()
}

pub(super) fn render_asset_detail_drawer(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let Some(detail) = store.assets.selected_detail.clone() else {
        return div().into_any_element();
    };
    let asset = detail.asset.clone();
    let local_path = store.selected_asset_local_path();
    let is_secret = asset.sensitivity == Sensitivity::Secret;

    let is_image_asset = asset.kind == AssetKind::Image
        || asset
            .mime_type
            .as_deref()
            .is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("image/"));
    let image_preview = if is_image_asset {
        local_path.as_ref().and_then(|p| {
            let meta = std::fs::metadata(p).ok()?;
            if !p.is_file() || meta.len() > 32 * 1024 * 1024 {
                return None;
            }
            let dims = sniff_image_dimensions(p)?;
            if u64::from(dims.0) * u64::from(dims.1) > 40_000_000 {
                return None;
            }
            Some((p.clone(), dims, meta.len()))
        })
    } else {
        None
    };

    let excerpt_preview = if image_preview.is_none() {
        if let Some(ref inline) = asset.inline_text
            && !inline.trim().is_empty()
        {
            Some(clamp_inline_text(inline))
        } else {
            local_path.as_deref().and_then(read_bounded_text_excerpt)
        }
    } else {
        None
    };

    let target_promote_scope = match asset.scope {
        AssetScope::Session => Some(AssetScope::Project),
        AssetScope::Project => Some(AssetScope::Global),
        AssetScope::Global => None,
    };
    let promote_disabled = is_secret || target_promote_scope.is_none();
    let promote_label = if is_secret {
        tr(locale, "Promote (Blocked: Secret)", "晋升 (已禁用: 机密)")
    } else {
        match target_promote_scope {
            Some(AssetScope::Project) => tr(locale, "Promote -> Project", "晋升至 Project"),
            Some(AssetScope::Global) => tr(locale, "Promote -> Global", "晋升至 Global"),
            Some(AssetScope::Session) | None => tr(locale, "Global Scope", "已处于全局作用域"),
        }
    };
    let promote_tooltip = if is_secret {
        tr(
            locale,
            "Secret assets cannot be promoted out of their owning scope",
            "敏感资产禁止晋升到更高作用域",
        )
    } else if target_promote_scope.is_none() {
        tr(
            locale,
            "Asset is already in Global scope",
            "资产已位于全局作用域",
        )
    } else {
        tr(
            locale,
            "Promote asset to the next higher scope",
            "将资产晋升至上一级作用域",
        )
    };

    let st_close = app_state.clone();
    let st_insert = app_state.clone();
    let st_promote = app_state.clone();
    let asset_for_insert = asset.clone();
    let local_for_insert = local_path.clone();

    v_flex()
        .id("assets-detail-drawer")
        .w(px(420.0))
        .flex_shrink_0()
        .h_full()
        .bg(pal.bg_surface)
        .border_l_1()
        .border_color(pal.border_subtle)
        // Header
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(asset.id.clone()),
                )
                .child(
                    icon_button(
                        "assets-drawer-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.store.select_asset(None);
                            cx.notify();
                        });
                    }),
                ),
        )
        // Scrollable detail body
        .child(
            div()
                .id("assets-drawer-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_4()
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        // Title + metadata badges
                        .child(
                            div()
                                .text_size(pal.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .line_height(gpui_kit::relative(1.35))
                                .child(asset.title.clone()),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .flex_wrap()
                                .child(badge_pill(
                                    scope_label(asset.scope, locale),
                                    pal.accent,
                                    pal.accent_soft,
                                    &pal,
                                ))
                                .child(badge_pill(
                                    kind_label(asset.kind, locale),
                                    pal.text_secondary,
                                    pal.bg_canvas,
                                    &pal,
                                ))
                                .child(badge_pill(
                                    storage_mode_label(asset.storage_mode, locale),
                                    pal.text_secondary,
                                    pal.bg_canvas,
                                    &pal,
                                ))
                                .when(is_secret, |row| {
                                    row.child(badge_pill(
                                        tr(locale, "SECRET · NO PROMOTE", "机密 · 禁止晋升"),
                                        pal.danger,
                                        pal.danger_soft,
                                        &pal,
                                    ))
                                }),
                        )
                        // Local path & MIME/size
                        .when(local_path.is_some() || asset.mime_type.is_some() || asset.size_bytes > 0, |col| {
                            let mut meta_lines = Vec::new();
                            if let Some(ref mime) = asset.mime_type {
                                meta_lines.push(format!("mime: {mime}"));
                            }
                            if asset.size_bytes > 0 {
                                meta_lines.push(format!("size: {}", format_file_size(asset.size_bytes)));
                            }
                            if let Some(ref p) = local_path {
                                meta_lines.push(format!("path: {}", p.display()));
                            }
                            col.child(
                                div()
                                    .w_full()
                                    .p_2()
                                    .rounded_md()
                                    .bg(pal.bg_canvas)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(meta_lines.join("\n")),
                            )
                        })
                        // Native image rendering
                        .when_some(image_preview, |col, (img_path, (w, h), bytes)| {
                            let fb_bg = pal.bg_canvas;
                            let fb_fg = pal.text_muted;
                            let fb_sz = pal.icon(24.0);
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(format!(
                                                "{} ({w}×{h} · {})",
                                                tr(locale, "Image Preview", "图片预览"),
                                                format_file_size(bytes)
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("assets-drawer-image-preview")
                                            .w_full()
                                            .h(px(220.0))
                                            .overflow_hidden()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                img(img_path)
                                                    .w_full()
                                                    .h(px(220.0))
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
                                            )
                                            .test_support(),
                                    ),
                            )
                        })
                        // Markdown summary rendered natively via pulldown_cmark / infra::markdown
                        .when(!asset.summary.trim().is_empty(), |col| {
                            let highlighter = store.highlighter.clone();
                            let segments = split_markdown_preserving_tables(&asset.summary);
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(tr(locale, "Summary", "摘要")),
                                    )
                                    .child(
                                        v_flex()
                                            .id("assets-drawer-summary-md")
                                            .w_full()
                                            .p_2p5()
                                            .gap_1p5()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .children(segments.into_iter().enumerate().map(|(idx, seg)| {
                                                match seg {
                                                    MarkdownSegment::Prose(chunk) => div()
                                                        .id(("asset-md-prose", idx))
                                                        .w_full()
                                                        .min_w_0()
                                                        .child(render_selectable_markdown_chunk(
                                                            app_state,
                                                            &format!("asset-md-{}-{idx}", asset.id),
                                                            chunk,
                                                            pal.fonts.xs,
                                                            pal.text_primary,
                                                            gpui_kit::relative(1.5),
                                                            palette,
                                                            locale,
                                                        ))
                                                        .into_any_element(),
                                                    MarkdownSegment::CodeBlock { language, code } => {
                                                        crate::ui::code_view::render_treesitter_code_card(
                                                            app_state,
                                                            &format!("asset-code-{}-{idx}", asset.id),
                                                            &language,
                                                            &code,
                                                            &highlighter,
                                                            palette,
                                                            locale,
                                                        )
                                                    }
                                                    MarkdownSegment::Table { .. } => {
                                                        div().into_any_element()
                                                    }
                                                }
                                            }))
                                            .test_support(),
                                    ),
                            )
                        })
                        // Bounded monospace preview for inline_text / small text file excerpt
                        .when_some(excerpt_preview, |col, (excerpt, truncated)| {
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(if truncated {
                                                tr(locale, "Content Preview (Truncated)", "内容预览（已截断）")
                                            } else {
                                                tr(locale, "Content Preview", "内容预览")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("assets-drawer-excerpt")
                                            .w_full()
                                            .p_2p5()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .font_family(pal.mono_font_family)
                                            .text_size(pal.fonts.micro)
                                            .line_height(gpui_kit::relative(1.45))
                                            .text_color(pal.text_primary)
                                            .child(excerpt)
                                            .test_support(),
                                    ),
                            )
                        })
                        // Structured attrs_json key/value table
                        .when(!asset.attrs_json.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(tr(locale, "Attributes", "结构化属性")),
                                    )
                                    .child(
                                        v_flex()
                                            .id("assets-drawer-attrs-table")
                                            .w_full()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .children(asset.attrs_json.iter().enumerate().map(|(idx, (k, v))| {
                                                let val_str = match v {
                                                    serde_json::Value::String(s) => s.clone(),
                                                    other => other.to_string(),
                                                };
                                                h_flex()
                                                    .w_full()
                                                    .px_2p5()
                                                    .py_1p5()
                                                    .gap_2()
                                                    .when(idx > 0, |row| {
                                                        row.border_t_1().border_color(pal.border_subtle)
                                                    })
                                                    .child(
                                                        div()
                                                            .w(px(120.0))
                                                            .flex_shrink_0()
                                                            .font_family(pal.mono_font_family)
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.text_muted)
                                                            .truncate()
                                                            .child(k.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .font_family(pal.mono_font_family)
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.text_primary)
                                                            .child(val_str),
                                                    )
                                            }))
                                            .test_support(),
                                    ),
                            )
                        })
                        // Clickable AssetLink relations (outbound + inbound)
                        .child(
                            v_flex()
                                .id("assets-drawer-links")
                                .w_full()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_muted)
                                        .child(format!(
                                            "{} ({})",
                                            tr(locale, "Links", "关联关系"),
                                            detail.outbound_links.len() + detail.inbound_links.len()
                                        )),
                                )
                                .when(
                                    detail.outbound_links.is_empty() && detail.inbound_links.is_empty(),
                                    |col| {
                                        col.child(
                                            div()
                                                .p_2()
                                                .rounded_md()
                                                .bg(pal.bg_canvas)
                                                .border_1()
                                                .border_color(pal.border_subtle)
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(tr(locale, "No linked assets yet.", "暂无关联资产。")),
                                        )
                                    },
                                )
                                .children(detail.outbound_links.iter().map(|lnk| {
                                    render_link_row(app_state, "assets-link-out", lnk, true, &pal)
                                }))
                                .children(detail.inbound_links.iter().map(|lnk| {
                                    render_link_row(app_state, "assets-link-in", lnk, false, &pal)
                                }))
                                .test_support(),
                        ),
                ),
        )
        // Actions Footer
        .child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .border_t_1()
                .border_color(pal.border_subtle)
                .child(
                    action_button(
                        "assets-drawer-insert-chat",
                        tr(locale, "Insert Reference into Chat", "插入引用到当前对话"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        let rec = asset_for_insert.clone();
                        let path = local_for_insert.clone();
                        st_insert.update(cx, |s, cx| {
                            s.store.add_composer_asset_chip(&rec, path.as_deref());
                            s.store.close_assets_explorer();
                            let loc = s.store.active_locale();
                            s.store.push_toast(
                                ToastLevel::Success,
                                tr(loc, "Attached asset reference to composer", "已将资产引用添加到输入框"),
                                Some(rec.title),
                            );
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "assets-drawer-promote",
                        promote_label,
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(if is_secret {
                        LucideIcon::Lock
                    } else {
                        LucideIcon::ArrowUpRight
                    }))
                    .disabled(promote_disabled)
                    .tooltip(promote_tooltip)
                    .when(!promote_disabled, |btn| {
                        btn.on_click(move |_, _, cx| {
                            let Some(target) = target_promote_scope else {
                                return;
                            };
                            st_promote.update(cx, |s, cx| {
                                let _ = s.store.promote_selected_asset(target);
                                cx.notify();
                            });
                        })
                    }),
                ),
        )
        .test_support()
        .into_any_element()
}
