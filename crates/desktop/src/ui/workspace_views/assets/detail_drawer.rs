//! Native pinned right-hand Master-Detail Asset Preview Drawer (`"assets-detail-drawer"`).
//!
//! Renders native images (`gpui_kit::img` + `ObjectFit::Contain` guarded by dimension sniffing),
//! Markdown summaries via `pulldown_cmark` / `infra::markdown`, bounded monospace file/inline
//! excerpts, structured `attrs_json` key/value tables, clickable `AssetLink` relations,
//! `Insert Reference into Chat`, and `Promote` (strictly disabled on `Sensitivity::Secret`).

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use gpui_kit::{ClipboardItem, MouseButton, ObjectFit, StyledImage as _, img};
use qioqio_assets::{AssetKind, AssetLink, AssetScope, LinkState, Sensitivity};

use super::super::*;
use super::edit_form::render_asset_edit_form;
use super::link_form::render_add_link_form;
use super::{badge_pill, kind_label, scope_label, storage_mode_label};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::DeleteConfirmTarget;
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

#[allow(clippy::too_many_arguments)]
fn render_link_row(
    app_state: &Entity<AppState>,
    id_prefix: &str,
    link: &AssetLink,
    peer_title: &str,
    outbound: bool,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let target_id = if outbound {
        link.dst_id.clone()
    } else {
        link.src_id.clone()
    };
    let target_click = target_id.clone();
    let st_nav = app_state.clone();
    let st_unlink = app_state.clone();
    let link_id_del = link.id.clone();
    let (state_fg, state_bg) = link_state_colors(link.state, pal);
    let direction_label = if outbound {
        format!("--({})--> {}", link.rel, peer_title)
    } else {
        format!("{} --({})-->", peer_title, link.rel)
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
                .gap_1p5()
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
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(badge_pill(
                            super::graph_view::link_state_label(link.state, locale),
                            state_fg,
                            state_bg,
                            pal,
                        ))
                        .child(
                            icon_button(
                                ElementId::Name(format!("{id_prefix}-del-{}", link.id).into()),
                                LucideIcon::X,
                                ControlSize::Compact,
                                pal,
                            )
                            .tooltip(tr(locale, "Remove link", "删除关联"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let id = link_id_del.clone();
                                st_unlink.update(cx, |s, cx| {
                                    let _ = s.store.delete_asset_link(&id);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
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

pub(super) fn detail_drawer_width(win_w: f32, in_graph_mode: bool) -> f32 {
    if in_graph_mode {
        if win_w < 1260.0 {
            284.0
        } else if win_w < 1480.0 {
            320.0
        } else {
            368.0
        }
    } else if win_w < 1260.0 {
        340.0
    } else if win_w < 1480.0 {
        372.0
    } else {
        416.0
    }
}

pub(super) fn render_asset_detail_drawer(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let (
        locale,
        detail,
        local_path,
        is_editing,
        link_draft_open,
        highlighter,
        outbound_titled,
        inbound_titled,
        link_candidates,
    ) = {
        let store = &app_state.read(cx).store;
        let locale = store.active_locale();
        let Some(detail) = store.assets.selected_detail.clone() else {
            return div().into_any_element();
        };
        let local_path = store.selected_asset_local_path();
        let is_editing = store.assets.editing_asset_id.as_deref() == Some(detail.asset.id.as_str());
        let link_draft_open = store.assets.link_draft_open;
        let outbound_titled: Vec<(AssetLink, String)> = detail
            .outbound_links
            .iter()
            .map(|lnk| {
                let title = store
                    .asset_title_by_id(&lnk.dst_id)
                    .unwrap_or_else(|| lnk.dst_id.clone());
                (lnk.clone(), title)
            })
            .collect();
        let inbound_titled: Vec<(AssetLink, String)> = detail
            .inbound_links
            .iter()
            .map(|lnk| {
                let title = store
                    .asset_title_by_id(&lnk.src_id)
                    .unwrap_or_else(|| lnk.src_id.clone());
                (lnk.clone(), title)
            })
            .collect();
        let link_candidates: Vec<(String, String)> = store
            .assets
            .graph_snapshot
            .as_ref()
            .map(|g| {
                g.nodes
                    .iter()
                    .filter(|n| n.id != detail.asset.id)
                    .map(|n| (n.id.clone(), n.title.clone()))
                    .collect()
            })
            .unwrap_or_else(|| {
                store
                    .assets
                    .items
                    .iter()
                    .filter(|r| r.id != detail.asset.id)
                    .map(|r| (r.id.clone(), r.title.clone()))
                    .collect()
            });
        (
            locale,
            detail,
            local_path,
            is_editing,
            link_draft_open,
            store.highlighter.clone(),
            outbound_titled,
            inbound_titled,
            link_candidates,
        )
    };
    let asset = detail.asset.clone();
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
    let promote_label = match target_promote_scope {
        Some(AssetScope::Project) => tr(locale, "Promote to project", "提升至项目"),
        Some(AssetScope::Global) => tr(locale, "Promote to global", "提升至全局"),
        _ => tr(locale, "Promote", "提升"),
    };
    let promote_tooltip = if is_secret {
        tr(locale, "Secret assets stay in their current scope", "机密资产仅保留在当前作用域")
    } else {
        promote_label
    };

    let st_close = app_state.clone();
    let st_edit_toggle = app_state.clone();
    let st_copy = app_state.clone();
    let st_open = app_state.clone();
    let st_reveal = app_state.clone();
    let st_insert = app_state.clone();
    let st_promote = app_state.clone();
    let st_delete = app_state.clone();
    let asset_for_insert = asset.clone();
    let local_for_insert = local_path.clone();
    let asset_id_for_edit = asset.id.clone();
    let del_target = DeleteConfirmTarget::for_asset(&asset);
    let is_ext_ref = asset.storage_mode == qioqio_assets::StorageMode::ExternalRef;

    let copy_payload: Option<(String, &'static str, &'static str)> = if let Some(ref p) = local_path {
        Some((
            p.display().to_string(),
            tr(locale, "Copy path", "复制路径"),
            tr(locale, "Copied asset path", "已复制资产路径"),
        ))
    } else if let Some(ref inline) = asset.inline_text
        && !inline.trim().is_empty()
    {
        Some((
            inline.clone(),
            tr(locale, "Copy content", "复制内容"),
            tr(locale, "Copied asset content", "已复制资产内容"),
        ))
    } else if !asset.summary.trim().is_empty() {
        Some((
            asset.summary.clone(),
            tr(locale, "Copy summary", "复制摘要"),
            tr(locale, "Copied asset summary", "已复制资产摘要"),
        ))
    } else {
        None
    };

    let edit_form: Option<AnyElement> = is_editing
        .then(|| render_asset_edit_form(app_state, &asset, locale, palette, window, cx));
    let add_link_form: Option<AnyElement> = link_draft_open.then(|| {
        render_add_link_form(
            app_state,
            &asset.id,
            &link_candidates,
            locale,
            palette,
            window,
            cx,
        )
    });
    let st_add_link_toggle = app_state.clone();
    let asset_id_for_link_toggle = asset.id.clone();

    let open_path_btn = local_path.clone().filter(|p| p.exists());
    let reveal_path_btn = local_path.clone().filter(|p| p.exists());

    let vp = window.viewport_size();
    let win_w = f32::from(vp.width);
    let win_h = f32::from(vp.height);
    let in_graph_mode =
        app_state.read(cx).store.assets.view_mode == crate::state::AssetViewMode::Graph;
    let drawer_w = px(detail_drawer_width(win_w, in_graph_mode));
    let img_preview_h = if win_h < 820.0 { px(176.0) } else { px(216.0) };

    v_flex()
        .id("assets-detail-drawer")
        .w(drawer_w)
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
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(pal.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .child(asset.title.clone()),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            icon_button(
                                "assets-drawer-edit-btn",
                                LucideIcon::Pencil,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Edit / Rename", "编辑 / 重命名"))
                            .on_click(move |_, _, cx| {
                                let id = asset_id_for_edit.clone();
                                st_edit_toggle.update(cx, |s, cx| {
                                    if s.store.assets.editing_asset_id.as_deref() == Some(id.as_str()) {
                                        s.store.cancel_editing_asset();
                                    } else {
                                        s.store.start_editing_asset(&id);
                                    }
                                    cx.notify();
                                });
                            }),
                        )
                        .when_some(copy_payload, |row, (payload, tip, toast_title)| {
                            row.child(
                                icon_button(
                                    "assets-drawer-copy-btn",
                                    LucideIcon::Copy,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tip)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(payload.clone()));
                                    st_copy.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            toast_title,
                                            None,
                                        );
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .when_some(open_path_btn, |row, p| {
                            row.child(
                                icon_button(
                                    "assets-drawer-open-btn",
                                    LucideIcon::ArrowUpRight,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(locale, "Open file", "打开文件"))
                                .on_click(move |_, _, cx| {
                                    let p = p.clone();
                                    st_open.update(cx, |s, cx| {
                                        s.store.open_asset_externally(&p);
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .when_some(reveal_path_btn, |row, p| {
                            row.child(
                                icon_button(
                                    "assets-drawer-reveal-btn",
                                    LucideIcon::FolderOpen,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(locale, "Reveal in folder", "在文件夹中显示"))
                                .on_click(move |_, _, cx| {
                                    let p = p.clone();
                                    st_reveal.update(cx, |s, cx| {
                                        s.store.reveal_asset_in_folder(&p);
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            icon_button(
                                "assets-drawer-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Close asset details", "关闭资产详情"))
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.select_asset(None);
                                    cx.notify();
                                });
                            }),
                        ),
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
                        .when_some(edit_form, gpui_kit::ParentElement::child)
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(format!("{} · {} · {}",
                                    scope_label(asset.scope, locale),
                                    kind_label(asset.kind, locale),
                                    storage_mode_label(asset.storage_mode, locale),
                                ))
                                .when(is_secret, |row| {
                                    row.child(badge_pill(
                                        tr(locale, "Secret", "机密"),
                                        pal.danger,
                                        pal.danger_soft,
                                        &pal,
                                    ))
                                }),
                        )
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
                                                "{w} × {h} · {}",
                                                format_file_size(bytes)
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("assets-drawer-image-preview")
                                            .w_full()
                                            .h(img_preview_h)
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
                                                    .h(img_preview_h)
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
                                                    MarkdownSegment::Image { alt, src } => {
                                                        crate::ui::messages_timeline::inline_image::render_inline_image_card(
                                                            app_state,
                                                            format!("asset-img-{}-{idx}", asset.id),
                                                            &alt,
                                                            &src,
                                                            None,
                                                            380.0,
                                                            240.0,
                                                            palette,
                                                            locale,
                                                        )
                                                    }
                                                    MarkdownSegment::Table { headers, rows } => {
                                                        let mut md = String::new();
                                                        if !headers.is_empty() {
                                                            md.push_str("| ");
                                                            md.push_str(&headers.join(" | "));
                                                            md.push_str(" |\n| ");
                                                            md.push_str(
                                                                &headers
                                                                    .iter()
                                                                    .map(|_| "---")
                                                                    .collect::<Vec<_>>()
                                                                    .join(" | "),
                                                            );
                                                            md.push_str(" |\n");
                                                        }
                                                        for row in rows {
                                                            md.push_str("| ");
                                                            md.push_str(&row.join(" | "));
                                                            md.push_str(" |\n");
                                                        }
                                                        div()
                                                            .id(("asset-md-tbl", idx))
                                                            .w_full()
                                                            .min_w_0()
                                                            .child(render_selectable_markdown_chunk(
                                                                app_state,
                                                                &format!(
                                                                    "asset-tbl-{}-{idx}",
                                                                    asset.id
                                                                ),
                                                                md,
                                                                pal.fonts.xs,
                                                                pal.text_primary,
                                                                gpui_kit::relative(1.5),
                                                                palette,
                                                                locale,
                                                            ))
                                                            .into_any_element()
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
                        // Secondary metadata stays available without competing with the preview.
                        .child(
                            v_flex()
                                .id("assets-drawer-technical-details")
                                .w_full()
                                .pt_2()
                                .gap_1()
                                .border_t_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(locale, "File details", "文件详情"))
                                .child(format!("ID: {}", asset.id))
                                .when_some(asset.mime_type.clone(), |col, mime| {
                                    col.child(format!("{}: {mime}", tr(locale, "Type", "类型")))
                                })
                                .when(asset.size_bytes > 0, |col| {
                                    col.child(format!("{}: {}", tr(locale, "Size", "大小"), format_file_size(asset.size_bytes)))
                                })
                                .when_some(local_path, |col, path| {
                                    col.child(format!("{}: {}", tr(locale, "Path", "路径"), path.display()))
                                }),
                        )
                        // Links section with human-readable titles, unlink actions, and inline + Add Link form
                        .child(
                            v_flex()
                                .id("assets-drawer-links")
                                .w_full()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(pal.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(pal.text_muted)
                                                .child(format!(
                                                    "{} ({})",
                                                    tr(locale, "Links", "关联"),
                                                    outbound_titled.len() + inbound_titled.len()
                                                )),
                                        )
                                        .child(
                                            action_button(
                                                "assets-drawer-add-link-btn",
                                                if link_draft_open {
                                                    tr(locale, "Close", "收起")
                                                } else {
                                                    tr(locale, "+ Add Link", "+ 添加关联")
                                                },
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let src = asset_id_for_link_toggle.clone();
                                                st_add_link_toggle.update(cx, |s, cx| {
                                                    s.store.assets.link_draft_open =
                                                        !s.store.assets.link_draft_open;
                                                    s.store.assets.link_draft_src_id =
                                                        s.store.assets.link_draft_open.then_some(src);
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                                .when_some(add_link_form, gpui_kit::ParentElement::child)
                                .children(outbound_titled.iter().map(|(lnk, title)| {
                                    render_link_row(
                                        app_state,
                                        "assets-link-out",
                                        lnk,
                                        title,
                                        true,
                                        locale,
                                        &pal,
                                    )
                                }))
                                .children(inbound_titled.iter().map(|(lnk, title)| {
                                    render_link_row(
                                        app_state,
                                        "assets-link-in",
                                        lnk,
                                        title,
                                        false,
                                        locale,
                                        &pal,
                                    )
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
                        tr(locale, "Reference in chat", "引用到对话"),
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
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .when(target_promote_scope.is_some(), |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        action_button(
                                            "assets-drawer-promote",
                                            promote_label,
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .w_full()
                                        .icon(Icon::new(if is_secret {
                                            LucideIcon::Lock
                                        } else {
                                            LucideIcon::ArrowUp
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
                        })
                        .child(
                            action_button(
                                "assets-drawer-delete",
                                if is_ext_ref {
                                    tr(locale, "Remove link", "移除引用")
                                } else {
                                    tr(locale, "Delete", "删除")
                                },
                                ControlTone::Danger,
                                ControlSize::Compact,
                                palette,
                            )
                            .when(target_promote_scope.is_none(), gpui_kit::Styled::w_full)
                            .icon(Icon::new(LucideIcon::Trash))
                            .on_click(move |_, _, cx| {
                                let target = del_target.clone();
                                st_delete.update(cx, |s, cx| {
                                    s.store.delete_confirm_modal = Some(target);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}
