//! Native pinned right-hand Master-Detail Asset Preview Drawer (`"assets-detail-drawer"`).
//!
//! Pure preview & fast-action inspector: renders native images (click to open lightbox),
//! Markdown summaries & notes/documents, Tree-sitter syntax-highlighted snippets/code,
//! clickable `#tags`, timestamps, status, missing ExternalRef warnings, clickable `attrs_json`
//! facet filters, inline 1-click `LinkState` cycling, searchable `+ Add Link`, multi-target
//! promotion (`Session -> Project` & `Session -> Global`), single-asset export, and subgraph focus.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use gpui_kit::{FontWeight, MouseButton, ObjectFit, StyledImage as _, img};
use qioqio_assets::{AssetKind, AssetLink, AssetRecord, AssetScope, LinkState, Sensitivity, StorageMode};

use super::super::*;
use super::link_form::render_add_link_form;
use super::{badge_pill, kind_label, scope_label, storage_mode_label};
use crate::domain::{ContextChip, ContextChipKind};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::DeleteConfirmTarget;
use crate::ui::composer::attachments::{format_file_size, sniff_image_dimensions};
use crate::ui::messages_timeline::code_block::render_selectable_markdown_chunk;

const MAX_EXCERPT_BYTES: usize = 16 * 1024;
const MAX_EXCERPT_LINES: usize = 80;
const MAX_EXPANDED_BYTES: usize = 128 * 1024;

type ExcerptCacheKey = (PathBuf, u128, u64, bool);
type ExcerptCacheMap = HashMap<ExcerptCacheKey, Option<(String, bool)>>;

fn text_excerpt_cache() -> &'static Mutex<ExcerptCacheMap> {
    static CACHE: OnceLock<Mutex<ExcerptCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_text_excerpt(path: &Path, expanded: bool) -> Option<(String, bool)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let key = (path.to_path_buf(), mtime_nanos, meta.len(), expanded);
    if let Ok(cache) = text_excerpt_cache().lock()
        && let Some(hit) = cache.get(&key)
    {
        return hit.clone();
    }
    let computed = read_text_excerpt_uncached(path, meta.len(), expanded);
    if let Ok(mut cache) = text_excerpt_cache().lock() {
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, computed.clone());
    }
    computed
}

fn read_text_excerpt_uncached(path: &Path, len: u64, expanded: bool) -> Option<(String, bool)> {
    let byte_cap = if expanded {
        MAX_EXPANDED_BYTES
    } else {
        MAX_EXCERPT_BYTES
    };
    let file = File::open(path).ok()?;
    let mut raw = Vec::with_capacity((byte_cap + 1).min(len as usize));
    file.take((byte_cap + 1) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    let truncated_bytes = raw.len() > byte_cap;
    raw.truncate(byte_cap);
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
    if expanded {
        return Some((valid_slice.to_owned(), truncated_bytes));
    }
    let lines: Vec<&str> = valid_slice.lines().collect();
    let truncated_lines = lines.len() > MAX_EXCERPT_LINES;
    let body = if truncated_lines {
        lines[..MAX_EXCERPT_LINES].join("\n")
    } else {
        valid_slice.to_owned()
    };
    Some((body, truncated_bytes || truncated_lines))
}

fn clamp_inline_text(raw: &str, expanded: bool) -> (String, bool) {
    if expanded {
        return (raw.to_owned(), false);
    }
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

fn infer_code_language(asset: &AssetRecord, local_path: Option<&Path>) -> Option<String> {
    if let Some(lang) = asset
        .attrs_json
        .get("language")
        .or_else(|| asset.attrs_json.get("lang"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(lang.to_owned());
    }
    if let Some(ext) = local_path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    {
        match ext.as_str() {
            "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cpp" | "cc"
            | "hpp" | "java" | "sol" | "json" | "toml" | "yaml" | "yml" | "sh" | "bash"
            | "sql" | "html" | "css" | "xml" => return Some(ext),
            _ => {}
        }
    }
    if asset.kind == AssetKind::Snippet {
        return Some("text".to_owned());
    }
    None
}

fn is_markdown_content(asset: &AssetRecord, local_path: Option<&Path>) -> bool {
    matches!(asset.kind, AssetKind::Note | AssetKind::Document)
        || local_path
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown"))
}

fn short_ts(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 19 {
        t[..19].replace('T', " ")
    } else {
        t.to_owned()
    }
}

fn next_link_state(state: LinkState) -> LinkState {
    match state {
        LinkState::Discovered => LinkState::Untested,
        LinkState::Untested => LinkState::Verified,
        LinkState::Verified => LinkState::Failed,
        LinkState::Failed => LinkState::Obsolete,
        LinkState::Obsolete => LinkState::Discovered,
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

fn render_markdown_box(
    app_state: &Entity<AppState>,
    id_base: &str,
    markdown_text: &str,
    highlighter: &crate::infra::syntax::SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let pal = *palette;
    let segments = split_markdown_preserving_tables(markdown_text);
    v_flex()
        .id(ElementId::Name(id_base.to_owned().into()))
        .w_full()
        .p_2p5()
        .gap_1p5()
        .rounded_lg()
        .bg(pal.bg_canvas)
        .border_1()
        .border_color(pal.border_subtle)
        .children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
            MarkdownSegment::Prose(chunk) => div()
                .id(ElementId::Name(format!("{id_base}-p-{idx}").into()))
                .w_full()
                .min_w_0()
                .child(render_selectable_markdown_chunk(
                    app_state,
                    &format!("{id_base}-prose-{idx}"),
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
                    &format!("{id_base}-code-{idx}"),
                    &language,
                    &code,
                    highlighter,
                    palette,
                    locale,
                )
            }
            MarkdownSegment::Image { alt, src } => {
                crate::ui::messages_timeline::inline_image::render_inline_image_card(
                    app_state,
                    format!("{id_base}-img-{idx}"),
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
                    .id(ElementId::Name(format!("{id_base}-t-{idx}").into()))
                    .w_full()
                    .min_w_0()
                    .child(render_selectable_markdown_chunk(
                        app_state,
                        &format!("{id_base}-tbl-{idx}"),
                        md,
                        pal.fonts.xs,
                        pal.text_primary,
                        gpui_kit::relative(1.5),
                        palette,
                        locale,
                    ))
                    .into_any_element()
            }
        }))
        .test_support()
        .into_any_element()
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
    let st_cycle = app_state.clone();
    let st_unlink = app_state.clone();
    let link_id_cycle = link.id.clone();
    let next_st = next_link_state(link.state);
    let link_id_del = link.id.clone();
    let (state_fg, state_bg) = link_state_colors(link.state, pal);
    let direction_label = if outbound {
        format!("--({})--> {}", link.rel, peer_title)
    } else {
        format!("{} --({})-->", peer_title, link.rel)
    };
    let state_tip = tr(
        locale,
        "Click to cycle link state (Discovered -> Untested -> Verified -> Failed -> Obsolete)",
        "点击就地切换关联状态（已发现 → 未测 → 已验证 → 失败 → 已废弃）",
    );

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
                        .child(
                            div()
                                .id(ElementId::Name(
                                    format!("{id_prefix}-state-{}", link.id).into(),
                                ))
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(state_tip).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let id = link_id_cycle.clone();
                                    st_cycle.update(cx, |s, cx| {
                                        let _ = s.store.update_asset_link_state(&id, next_st);
                                        cx.notify();
                                    });
                                })
                                .child(badge_pill(
                                    super::graph_view::link_state_label(link.state, locale),
                                    state_fg,
                                    state_bg,
                                    pal,
                                ))
                                .test_support(),
                        )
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
        376.0
    } else {
        420.0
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
        link_draft_open,
        content_expanded,
        highlighter,
        outbound_titled,
        inbound_titled,
        link_candidates,
        in_graph_mode,
    ) = {
        let store = &app_state.read(cx).store;
        let locale = store.active_locale();
        let Some(detail) = store.assets.selected_detail.clone() else {
            return div().into_any_element();
        };
        let local_path = store.selected_asset_local_path();
        let link_draft_open = store.assets.link_draft_open;
        let content_expanded = store.assets.drawer_content_expanded;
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
        // Only offer link candidates within the SAME scope DB as `detail.asset.scope`.
        let asset_scope = detail.asset.scope;
        let link_candidates: Vec<(String, String)> = if store.assets.scope == asset_scope
            && let Some(ref g) = store.assets.graph_snapshot
        {
            g.nodes
                .iter()
                .filter(|n| n.id != detail.asset.id)
                .map(|n| (n.id.clone(), n.title.clone()))
                .collect()
        } else {
            store
                .assets
                .items
                .iter()
                .filter(|r| r.scope == asset_scope && r.id != detail.asset.id)
                .map(|r| (r.id.clone(), r.title.clone()))
                .collect()
        };
        (
            locale,
            detail,
            local_path,
            link_draft_open,
            content_expanded,
            store.highlighter.clone(),
            outbound_titled,
            inbound_titled,
            link_candidates,
            store.assets.view_mode == crate::state::AssetViewMode::Graph,
        )
    };
    let asset = detail.asset.clone();
    let is_secret = asset.sensitivity == Sensitivity::Secret;
    let is_ext_ref = asset.storage_mode == StorageMode::ExternalRef;
    let ext_file_missing = is_ext_ref && local_path.as_ref().is_none_or(|p| !p.exists());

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
            Some(clamp_inline_text(inline, content_expanded))
        } else {
            local_path
                .as_deref()
                .and_then(|p| read_text_excerpt(p, content_expanded))
        }
    } else {
        None
    };

    let code_lang = infer_code_language(&asset, local_path.as_deref());
    let render_as_markdown = is_markdown_content(&asset, local_path.as_deref());

    let promote_targets: Vec<AssetScope> = match asset.scope {
        AssetScope::Session => vec![AssetScope::Project, AssetScope::Global],
        AssetScope::Project => vec![AssetScope::Global],
        AssetScope::Global => Vec::new(),
    };

    let st_close = app_state.clone();
    let st_edit = app_state.clone();
    let st_focus = app_state.clone();
    let st_export = app_state.clone();
    let st_open = app_state.clone();
    let st_reveal = app_state.clone();
    let st_insert = app_state.clone();
    let st_delete = app_state.clone();
    let st_expand = app_state.clone();
    let asset_for_insert = asset.clone();
    let asset_for_export = asset.clone();
    let local_for_insert = local_path.clone();
    let asset_id_for_edit = asset.id.clone();
    let asset_id_for_focus = asset.id.clone();
    let asset_scope_for_focus = asset.scope;
    let del_target = DeleteConfirmTarget::for_asset(&asset);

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
    let drawer_w = px(detail_drawer_width(win_w, in_graph_mode));
    let img_preview_h = if win_h < 820.0 { px(176.0) } else { px(216.0) };

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id("assets-detail-drawer")
            .w(drawer_w)
            .flex_shrink_0()
            .h_full()
            .bg(pal.bg_surface)
            .border_l_1()
            .border_color(pal.border_subtle),
        false,
        true,
        window,
        cx,
    )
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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .child(asset.title.clone()),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .child(
                            icon_button(
                                "assets-drawer-edit-btn",
                                LucideIcon::Pencil,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Edit Asset", "编辑资产"))
                            .on_click(move |_, _, cx| {
                                let id = asset_id_for_edit.clone();
                                st_edit.update(cx, |s, cx| {
                                    s.store.start_editing_asset(&id);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "assets-drawer-focus-btn",
                                LucideIcon::GitFork,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(
                                locale,
                                "Focus related subgraph (1-6 hops)",
                                "聚焦此实体的关联子树",
                            ))
                            .on_click(move |_, _, cx| {
                                let id = asset_id_for_focus.clone();
                                st_focus.update(cx, |s, cx| {
                                    s.store.set_assets_focus_root(asset_scope_for_focus, id);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "assets-drawer-export-btn",
                                LucideIcon::Download,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Export / Save as…", "导出 / 另存为…"))
                            .on_click(move |_, _, cx| {
                                let dir = st_export
                                    .read(cx)
                                    .store
                                    .active_workdir()
                                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                                let fname = crate::state::DesktopStore::suggested_export_filename(
                                    &asset_for_export,
                                );
                                let rx = cx.prompt_for_new_path(&dir, Some(&fname));
                                let weak = st_export.downgrade();
                                let sc = asset_for_export.scope;
                                let id = asset_for_export.id.clone();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let _ = weak.update(cx, |s, cx| {
                                            let _ = s.store.export_asset_to_path(sc, &id, &dest);
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        )
                        .when_some(copy_payload, |row, (payload, tip, _toast_title)| {
                            row.child(crate::ui::controls::QuietCopyIcon::new(
                                "assets-drawer-copy-btn",
                                payload,
                                tip,
                                palette,
                            ))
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
                        // Metadata badges: Scope, Kind, Storage, Status, Secret
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(format!(
                                    "{} · {} · {}",
                                    scope_label(asset.scope, locale),
                                    kind_label(asset.kind, locale),
                                    storage_mode_label(asset.storage_mode, locale),
                                ))
                                .child(badge_pill(
                                    &asset.status,
                                    if asset.status.eq_ignore_ascii_case("active") {
                                        pal.success
                                    } else {
                                        pal.text_muted
                                    },
                                    if asset.status.eq_ignore_ascii_case("active") {
                                        pal.success_soft
                                    } else {
                                        pal.bg_canvas
                                    },
                                    &pal,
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
                        // Clickable #tags strip
                        .when(!asset.tags.is_empty(), |col| {
                            col.child(
                                h_flex()
                                    .id("assets-drawer-tags")
                                    .w_full()
                                    .flex_wrap()
                                    .gap_1()
                                    .children(asset.tags.iter().map(|tag| {
                                        let t_click = tag.clone();
                                        let st_t = app_state.clone();
                                        div()
                                            .id(ElementId::Name(
                                                format!("assets-drawer-tag-{tag}").into(),
                                            ))
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                let t = t_click.clone();
                                                st_t.update(cx, |s, cx| {
                                                    let cur = s.store.assets.tag_filter.as_deref();
                                                    let next = (!cur.is_some_and(|c| {
                                                        c.eq_ignore_ascii_case(&t)
                                                    }))
                                                    .then_some(t);
                                                    s.store.set_assets_tag_filter(next);
                                                    cx.notify();
                                                });
                                            })
                                            .child(badge_pill(
                                                &format!("#{tag}"),
                                                pal.accent,
                                                pal.accent_soft,
                                                &pal,
                                            ))
                                            .test_support()
                                    }))
                                    .test_support(),
                            )
                        })
                        // Missing external file warning
                        .when(ext_file_missing, |col| {
                            col.child(
                                h_flex()
                                    .id("assets-drawer-missing-file")
                                    .w_full()
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_md()
                                    .bg(pal.warning_soft)
                                    .border_1()
                                    .border_color(pal.warning.opacity(0.4))
                                    .child(
                                        Icon::new(LucideIcon::TriangleAlert)
                                            .size(pal.icon(13.0))
                                            .text_color(pal.warning),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(pal.fonts.micro)
                                            .text_color(pal.warning)
                                            .child(tr(
                                                locale,
                                                "External linked file was moved or deleted from disk.",
                                                "外部引用的原文件已移动或从磁盘删除。",
                                            )),
                                    )
                                    .test_support(),
                            )
                        })
                        // Native image rendering (click for fullscreen lightbox!)
                        .when_some(image_preview, |col, (img_path, (w, h), bytes)| {
                            let fb_bg = pal.bg_canvas;
                            let fb_fg = pal.text_muted;
                            let fb_sz = pal.icon(24.0);
                            let chip = ContextChip {
                                id: format!("asset-lightbox-{}", asset.id),
                                kind: ContextChipKind::Image,
                                label: asset.title.clone(),
                                detail: img_path.to_string_lossy().into_owned(),
                            };
                            let st_lb = app_state.clone();
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(format!(
                                                "{w} × {h} · {} · {}",
                                                format_file_size(bytes),
                                                tr(locale, "Click to zoom", "点击查看大图")
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("assets-drawer-image-preview")
                                            .w_full()
                                            .h(img_preview_h)
                                            .overflow_hidden()
                                            .rounded_lg()
                                            .cursor_pointer()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .hover(|s| s.border_color(pal.accent))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_click(move |_, _, cx| {
                                                let target = chip.clone();
                                                st_lb.update(cx, |s, cx| {
                                                    s.store.open_attachment_preview(target, None);
                                                    cx.notify();
                                                });
                                            })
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
                        // Markdown summary
                        .when(!asset.summary.trim().is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(tr(locale, "Summary", "摘要")),
                                    )
                                    .child(render_markdown_box(
                                        app_state,
                                        "assets-drawer-summary-md",
                                        &asset.summary,
                                        &highlighter,
                                        palette,
                                        locale,
                                    )),
                            )
                        })
                        // Rich content preview: Markdown for Note/Document, Tree-sitter for Snippet/Code, selectable text otherwise + Expand Full!
                        .when_some(excerpt_preview, |col, (excerpt, truncated)| {
                            let show_expand_btn = truncated || content_expanded;
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_muted)
                                                    .child(if truncated {
                                                        tr(
                                                            locale,
                                                            "Content Preview (Truncated)",
                                                            "内容预览（已截断）",
                                                        )
                                                    } else {
                                                        tr(locale, "Content", "正文内容")
                                                    }),
                                            )
                                            .when(show_expand_btn, |r| {
                                                r.child(
                                                    action_button(
                                                        "assets-drawer-expand-content",
                                                        if content_expanded {
                                                            tr(locale, "Collapse", "收起")
                                                        } else {
                                                            tr(locale, "Expand full", "展开全文")
                                                        },
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        st_expand.update(cx, |s, cx| {
                                                            s.store.assets.drawer_content_expanded =
                                                                !s.store
                                                                    .assets
                                                                    .drawer_content_expanded;
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            }),
                                    )
                                    .child(if let Some(ref lang) = code_lang {
                                        div()
                                            .id("assets-drawer-excerpt")
                                            .w_full()
                                            .child(
                                                crate::ui::code_view::render_treesitter_code_card(
                                                    app_state,
                                                    &format!("asset-snip-{}", asset.id),
                                                    lang,
                                                    &excerpt,
                                                    &highlighter,
                                                    palette,
                                                    locale,
                                                ),
                                            )
                                            .test_support()
                                            .into_any_element()
                                    } else if render_as_markdown {
                                        render_markdown_box(
                                            app_state,
                                            "assets-drawer-excerpt",
                                            &excerpt,
                                            &highlighter,
                                            palette,
                                            locale,
                                        )
                                    } else {
                                        div()
                                            .id("assets-drawer-excerpt")
                                            .w_full()
                                            .p_2p5()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .child(render_selectable_markdown_chunk(
                                                app_state,
                                                &format!("asset-txt-{}", asset.id),
                                                excerpt,
                                                pal.fonts.micro,
                                                pal.text_primary,
                                                gpui_kit::relative(1.45),
                                                palette,
                                                locale,
                                            ))
                                            .test_support()
                                            .into_any_element()
                                    }),
                            )
                        })
                        // Structured attrs_json key/value table (click any value to filter!)
                        .when(!asset.attrs_json.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(tr(
                                                locale,
                                                "Attributes (click value to filter)",
                                                "结构化属性（点击值可筛选）",
                                            )),
                                    )
                                    .child(
                                        v_flex()
                                            .id("assets-drawer-attrs-table")
                                            .w_full()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .children(asset.attrs_json.iter().enumerate().map(
                                                |(idx, (k, v))| {
                                                    let val_str = match v {
                                                        serde_json::Value::String(s) => s.clone(),
                                                        other => other.to_string(),
                                                    };
                                                    let k_f = k.clone();
                                                    let v_f = val_str.clone();
                                                    let st_af = app_state.clone();
                                                    h_flex()
                                                        .id(("assets-drawer-attr-row", idx))
                                                        .w_full()
                                                        .px_2p5()
                                                        .py_1p5()
                                                        .gap_2()
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(pal.bg_row_hover))
                                                        .when(idx > 0, |row| {
                                                            row.border_t_1()
                                                                .border_color(pal.border_subtle)
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let kf = k_f.clone();
                                                            let vf = v_f.clone();
                                                            st_af.update(cx, |s, cx| {
                                                                s.store
                                                                    .toggle_assets_attr_filter(
                                                                        kf, vf,
                                                                    );
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(
                                                            div()
                                                                .w(px(116.0))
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
                                                },
                                            ))
                                            .test_support(),
                                    ),
                            )
                        })
                        // Technical details & Timestamps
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
                                .child(tr(locale, "Details", "元信息"))
                                .child(format!("ID: {}", asset.id))
                                .child(format!(
                                    "{}: {}",
                                    tr(locale, "Created", "创建于"),
                                    short_ts(&asset.created_at)
                                ))
                                .child(format!(
                                    "{}: {}",
                                    tr(locale, "Updated", "更新于"),
                                    short_ts(&asset.updated_at)
                                ))
                                .when_some(asset.mime_type.clone(), |col, mime| {
                                    col.child(format!("{}: {mime}", tr(locale, "Type", "类型")))
                                })
                                .when(asset.size_bytes > 0, |col| {
                                    col.child(format!(
                                        "{}: {}",
                                        tr(locale, "Size", "大小"),
                                        format_file_size(asset.size_bytes)
                                    ))
                                })
                                .when_some(local_path, |col, path| {
                                    col.child(format!(
                                        "{}: {}",
                                        tr(locale, "Path", "路径"),
                                        path.display()
                                    ))
                                }),
                        )
                        // Links section with inline state cycling + searchable + Add Link form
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
                                                .font_weight(FontWeight::SEMIBOLD)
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
                                                    s.store.assets.link_draft_src_id = s
                                                        .store
                                                        .assets
                                                        .link_draft_open
                                                        .then_some(src);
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
                            cx.notify();
                        });
                    }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .children(promote_targets.iter().enumerate().map(|(pidx, &target)| {
                            let st_p = app_state.clone();
                            let btn_id = if pidx == 0 {
                                "assets-drawer-promote"
                            } else {
                                "assets-drawer-promote-global"
                            };
                            let label = match target {
                                AssetScope::Project => tr(locale, "To project", "提升至项目"),
                                AssetScope::Global => tr(locale, "To global", "提升至全局"),
                                AssetScope::Session => tr(locale, "Promote", "提升"),
                            };
                            let tip = if is_secret {
                                tr(
                                    locale,
                                    "Secret assets stay in their current scope",
                                    "机密资产仅保留在当前作用域",
                                )
                            } else {
                                label
                            };
                            div().flex_1().min_w_0().child(
                                action_button(
                                    btn_id,
                                    label,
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
                                .disabled(is_secret)
                                .tooltip(tip)
                                .when(!is_secret, |btn| {
                                    btn.on_click(move |_, _, cx| {
                                        st_p.update(cx, |s, cx| {
                                            let _ = s.store.promote_selected_asset(target);
                                            cx.notify();
                                        });
                                    })
                                }),
                            )
                        }))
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
                            .when(promote_targets.is_empty(), gpui_kit::Styled::w_full)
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
