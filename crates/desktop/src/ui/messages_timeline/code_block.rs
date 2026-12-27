//! Markdown prose styling helpers for `messages_timeline`.
//!
//! Shared selectable code blocks (`render_selectable_code_body`, `render_treesitter_code_card`)
//! now live in `crate::ui::code_view` and are re-exported from `messages_timeline::mod`.

use gpui_kit::base::text::TextViewStyle as BaseTextViewStyle;
use gpui_kit::{ClickEvent, MouseButton};

use super::*;

fn editorial_heading_size(level: u8, base: gpui_kit::Pixels) -> gpui_kit::Pixels {
    let base_px = f32::from(base);
    let factor = match level {
        1 => 1.36,
        2 => 1.20,
        3 => 1.08,
        4 => 1.00,
        _ => 0.94,
    };
    px(((base_px * factor) * 2.0).round() / 2.0)
}

fn table_frame_refinement(palette: &DesktopPalette) -> StyleRefinement {
    let mut table = StyleRefinement::default()
        .rounded_lg()
        .border_1()
        .border_color(palette.border_subtle);
    table.overflow.x = Some(Overflow::Scroll);
    table
}

fn table_head_refinement(palette: &DesktopPalette) -> StyleRefinement {
    StyleRefinement::default()
        .bg(palette.bg_sidebar.opacity(if palette.is_dark { 0.8 } else { 0.65 }))
        .text_size(palette.fs(12.0))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(palette.text_secondary)
}

fn table_cell_refinement(palette: &DesktopPalette) -> StyleRefinement {
    // Transparent cell border suppresses heavy vertical Excel-style column dividers while
    // preserving clean horizontal hairline row separators from `style.border()`.
    StyleRefinement::default()
        .px_3p5()
        .py_2()
        .text_size(palette.fs(13.0))
        .border_color(gpui_kit::transparent_black())
}

pub(crate) fn markdown_text_view_style(palette: &DesktopPalette) -> TextViewStyle {
    let mut style = TextViewStyle::default()
        .paragraph_gap(gpui_kit::rems(0.78))
        .heading_font_size(editorial_heading_size)
        .table(table_frame_refinement(palette))
        .table_head(table_head_refinement(palette))
        .table_cell(table_cell_refinement(palette))
        .inline_code(HighlightStyle {
            background_color: Some(palette.inline_code_bg()),
            color: Some(palette.inline_code_fg()),
            ..Default::default()
        });
    style.heading_base_font_size = palette.fonts.body;
    style.is_dark = palette.is_dark;
    style
}

fn base_markdown_text_view_style(
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    palette: &DesktopPalette,
) -> BaseTextViewStyle {
    let heading_fg = palette.text_primary;
    BaseTextViewStyle::default()
        .with_foreground(text_color)
        .with_muted_foreground(palette.text_muted)
        .with_link(palette.markdown_link_fg())
        .with_selection(palette.accent.opacity(if palette.is_dark { 0.34 } else { 0.22 }))
        .with_code_background(palette.bg_sidebar.opacity(if palette.is_dark { 0.8 } else { 0.65 }))
        .with_border(palette.border_subtle)
        .with_paragraph_gap(gpui_kit::rems(0.78))
        .with_heading(move |level| {
            let heading_sz = editorial_heading_size(level, font_size);
            let weight = if level <= 2 {
                gpui_kit::FontWeight::BOLD
            } else {
                gpui_kit::FontWeight::SEMIBOLD
            };
            let mut style = StyleRefinement::default()
                .text_size(heading_sz)
                .font_weight(weight)
                .text_color(heading_fg);
            if level == 1 {
                style = style.line_height(gpui_kit::relative(1.32));
            }
            style
        })
        .with_list_style(
            StyleRefinement::default()
                .min_w(px(22.0))
                .pr(px(7.0)),
        )
        .with_table(table_frame_refinement(palette))
        .with_table_head(table_head_refinement(palette))
        .with_table_cell(table_cell_refinement(palette))
        .with_table_row_hover(palette.bg_row_hover.opacity(if palette.is_dark { 0.35 } else { 0.45 }))
        .with_inline_code(HighlightStyle {
            background_color: Some(palette.inline_code_bg()),
            color: Some(palette.inline_code_fg()),
            ..Default::default()
        })
        .with_dark(palette.is_dark)
}

pub(crate) fn markdown_inline_code_refinement(
    enclosing_font_size: gpui_kit::Pixels,
    palette: &DesktopPalette,
) -> StyleRefinement {
    StyleRefinement::default()
        .font_family(palette.mono_font_family)
        .text_size(palette.inline_code_font_size(enclosing_font_size))
        .bg(palette.inline_code_bg())
        .text_color(palette.inline_code_fg())
        .border_0()
        .px(px(5.0))
        .rounded(px(5.0))
}

pub(crate) fn markdown_blockquote_refinement(palette: &DesktopPalette) -> StyleRefinement {
    StyleRefinement::default()
        .border_l_2()
        .border_color(palette.border)
        .pl_3()
        .text_color(palette.text_secondary)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_selectable_markdown_chunk(
    app_state: &Entity<AppState>,
    id: &str,
    chunk: String,
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    line_height: gpui_kit::DefiniteLength,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    render_selectable_markdown_chunk_with_citations_and_paths(
        app_state,
        id,
        chunk,
        0,
        None,
        &[],
        font_size,
        text_color,
        line_height,
        palette,
        locale,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_selectable_markdown_chunk_with_citations_and_paths(
    app_state: &Entity<AppState>,
    id: &str,
    chunk: String,
    known_source_count: usize,
    project_root: Option<&str>,
    workspace_files: &[String],
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    line_height: gpui_kit::DefiniteLength,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let with_citations = crate::state::rewrite_research_citations(&chunk, known_source_count);
    let rendered =
        path_links::rewrite_markdown_path_links(&with_citations, project_root, workspace_files);
    let st_tbl = app_state.clone();
    let st_link = app_state.clone();
    let pal = *palette;
    let tip_root = project_root.map(str::to_owned);
    let click_root = project_root.map(str::to_owned);
    let is_dark = palette.is_dark;
    BaseTextView::markdown(ElementId::Name(id.to_owned().into()), rendered)
        .selectable(true)
        .style(base_markdown_text_view_style(font_size, text_color, palette))
        .inline_code_style(markdown_inline_code_refinement(font_size, palette))
        .blockquote_style(markdown_blockquote_refinement(palette))
        .line_height(line_height)
        .text_size(font_size)
        .text_color(text_color)
        .image_source(move |uri| {
            if let Some(icon_img) =
                crate::ui::file_icons::resolve_markdown_icon_image(uri.as_ref(), is_dark)
            {
                gpui_kit::ImageSource::Image(icon_img)
            } else {
                gpui_kit::ImageSource::from(uri.clone())
            }
        })
        .link_tooltip(move |url, window, cx| {
            let label = if let Some(source_idx) = crate::state::parse_citation_href(url.as_ref()) {
                match locale {
                    Locale::EnUs => format!("Source #{source_idx}"),
                    Locale::ZhCn => format!("来源 #{source_idx}"),
                }
            } else if let Some(target) =
                path_links::parse_workspace_link_url(url.as_ref(), tip_root.as_deref(), &[])
            {
                match target {
                    path_links::WorkspacePathTarget::File {
                        rel_path,
                        line_label,
                        ..
                    } => {
                        let full = match line_label {
                            Some(ll) => format!("{rel_path}:{ll}"),
                            None => rel_path,
                        };
                        match locale {
                            Locale::EnUs => format!("{full} · Click to preview"),
                            Locale::ZhCn => format!("{full} · 点击预览"),
                        }
                    }
                    path_links::WorkspacePathTarget::Directory { rel_dir } => match locale {
                        Locale::EnUs => format!("{rel_dir}/ · Click to list directory"),
                        Locale::ZhCn => format!("{rel_dir}/ · 点击查看目录"),
                    },
                }
            } else {
                url.to_string()
            };
            Tooltip::new(label).build(window, cx)
        })
        .on_link_click(move |url, ev, window, cx| {
            handle_markdown_link_click(
                url.as_ref(),
                ev,
                &st_link,
                click_root.as_deref(),
                locale,
                window,
                cx,
            );
        })
        .table_actions(move |table: &TableData, _, _| {
            let md = table.markdown.clone();
            let st_cp = st_tbl.clone();
            h_flex().w_full().justify_end().child(
                h_flex()
                    .id("copy-table-btn")
                    .cursor_pointer()
                    .h(px(22.0))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .hover(move |s| s.bg(pal.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied table", "已复制表格"),
                                None,
                            );
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(LucideIcon::Copy)
                            .size(pal.icon(11.0))
                            .text_color(pal.text_muted),
                    )
                    .child(
                        inline_label(
                            tr(locale, "Copy table", "复制表格"),
                            pal.fonts.micro,
                            &pal,
                        )
                        .text_color(pal.text_muted),
                    )
                    .test_support(),
            )
        })
}

/// Timeline-aware Markdown renderer backed by a keyed `TextViewState` so `Ctrl+F` / `Cmd+F`
/// in-conversation search can paint `RangeHighlight` spans (including across inline code and
/// folded path links) and reveal exact lines via `on_reveal`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_searchable_markdown_chunk(
    app_state: &Entity<AppState>,
    id: &str,
    chunk: String,
    known_source_count: usize,
    project_root: Option<&str>,
    workspace_files: &[String],
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    line_height: gpui_kit::DefiniteLength,
    search: Option<thread_search::TextSearchHighlight<'_>>,
    scroll_handle: &ScrollHandle,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let with_citations = crate::state::rewrite_research_citations(&chunk, known_source_count);
    let rendered =
        path_links::rewrite_markdown_path_links(&with_citations, project_root, workspace_files);
    let state = thread_search::sync_text_view_search_highlights(
        id,
        &rendered,
        search,
        palette,
        window,
        cx,
    );
    let st_tbl = app_state.clone();
    let st_link = app_state.clone();
    let pal = *palette;
    let tip_root = project_root.map(str::to_owned);
    let click_root = project_root.map(str::to_owned);
    let reveal_handler =
        thread_search::make_reveal_scroll_handler(app_state.clone(), scroll_handle.clone());
    let is_dark = palette.is_dark;
    BaseTextView::new(&state)
        .selectable(true)
        .style(base_markdown_text_view_style(font_size, text_color, palette))
        .inline_code_style(markdown_inline_code_refinement(font_size, palette))
        .blockquote_style(markdown_blockquote_refinement(palette))
        .line_height(line_height)
        .text_size(font_size)
        .text_color(text_color)
        .image_source(move |uri| {
            if let Some(icon_img) =
                crate::ui::file_icons::resolve_markdown_icon_image(uri.as_ref(), is_dark)
            {
                gpui_kit::ImageSource::Image(icon_img)
            } else {
                gpui_kit::ImageSource::from(uri.clone())
            }
        })
        .on_reveal(reveal_handler)
        .link_tooltip(move |url, window, cx| {
            let label = if let Some(source_idx) = crate::state::parse_citation_href(url.as_ref()) {
                match locale {
                    Locale::EnUs => format!("Source #{source_idx}"),
                    Locale::ZhCn => format!("来源 #{source_idx}"),
                }
            } else if let Some(target) =
                path_links::parse_workspace_link_url(url.as_ref(), tip_root.as_deref(), &[])
            {
                match target {
                    path_links::WorkspacePathTarget::File {
                        rel_path,
                        line_label,
                        ..
                    } => {
                        let full = match line_label {
                            Some(ll) => format!("{rel_path}:{ll}"),
                            None => rel_path,
                        };
                        match locale {
                            Locale::EnUs => format!("{full} · Click to preview"),
                            Locale::ZhCn => format!("{full} · 点击预览"),
                        }
                    }
                    path_links::WorkspacePathTarget::Directory { rel_dir } => match locale {
                        Locale::EnUs => format!("{rel_dir}/ · Click to list directory"),
                        Locale::ZhCn => format!("{rel_dir}/ · 点击查看目录"),
                    },
                }
            } else {
                url.to_string()
            };
            Tooltip::new(label).build(window, cx)
        })
        .on_link_click(move |url, ev, window, cx| {
            handle_markdown_link_click(
                url.as_ref(),
                ev,
                &st_link,
                click_root.as_deref(),
                locale,
                window,
                cx,
            );
        })
        .table_actions(move |table: &TableData, _, _| {
            let md = table.markdown.clone();
            let st_cp = st_tbl.clone();
            h_flex().w_full().justify_end().child(
                h_flex()
                    .id("copy-table-btn")
                    .cursor_pointer()
                    .h(px(22.0))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .hover(move |s| s.bg(pal.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied table", "已复制表格"),
                                None,
                            );
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(LucideIcon::Copy)
                            .size(pal.icon(11.0))
                            .text_color(pal.text_muted),
                    )
                    .child(
                        inline_label(
                            tr(locale, "Copy table", "复制表格"),
                            pal.fonts.micro,
                            &pal,
                        )
                        .text_color(pal.text_muted),
                    )
                    .test_support(),
            )
        })
}

/// Renders plain Markdown (user messages, expanded thinking) with `Ctrl+F` range highlight support.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_searchable_plain_markdown(
    app_state: &Entity<AppState>,
    id: &str,
    markdown: String,
    font_size: gpui_kit::Pixels,
    text_color: Hsla,
    line_height: gpui_kit::DefiniteLength,
    search: Option<thread_search::TextSearchHighlight<'_>>,
    scroll_handle: &ScrollHandle,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let state = thread_search::sync_text_view_search_highlights(
        id,
        &markdown,
        search,
        palette,
        window,
        cx,
    );
    let reveal_handler =
        thread_search::make_reveal_scroll_handler(app_state.clone(), scroll_handle.clone());
    let is_dark = palette.is_dark;
    BaseTextView::new(&state)
        .selectable(true)
        .style(base_markdown_text_view_style(font_size, text_color, palette))
        .inline_code_style(markdown_inline_code_refinement(font_size, palette))
        .blockquote_style(markdown_blockquote_refinement(palette))
        .line_height(line_height)
        .text_size(font_size)
        .text_color(text_color)
        .image_source(move |uri| {
            if let Some(icon_img) =
                crate::ui::file_icons::resolve_markdown_icon_image(uri.as_ref(), is_dark)
            {
                gpui_kit::ImageSource::Image(icon_img)
            } else {
                gpui_kit::ImageSource::from(uri.clone())
            }
        })
        .on_reveal(reveal_handler)
}

fn handle_markdown_link_click(
    url: &str,
    ev: &ClickEvent,
    app_state: &Entity<AppState>,
    click_root: Option<&str>,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(source_idx) = crate::state::parse_citation_href(url) {
        app_state.update(cx, |s, cx| {
            s.store.open_research_source(source_idx);
            cx.notify();
        });
        return;
    }
    let workspace_files_snap = app_state.read(cx).store.workspace_files.clone();
    let active_root = app_state
        .read(cx)
        .store
        .active_workdir()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| click_root.map(str::to_owned));
    if let Some(target) =
        path_links::parse_workspace_link_url(url, active_root.as_deref(), &workspace_files_snap)
    {
        app_state.update(cx, |s, cx| {
            match target {
                path_links::WorkspacePathTarget::File {
                    rel_path,
                    line_ranges,
                    ..
                } => {
                    s.store
                        .open_file_tree_preview_with_lines(&rel_path, &line_ranges);
                }
                path_links::WorkspacePathTarget::Directory { rel_dir } => {
                    s.store.open_directory_in_file_tree(&rel_dir);
                }
            }
            cx.notify();
        });
        return;
    }

    if crate::domain::validate_web_url(url).is_ok() {
        if let ClickEvent::Mouse(mouse) = ev {
            if mouse.up.button == MouseButton::Right {
                let st_web = app_state.clone();
                let url_web = url.to_owned();
                let url_sys = url.to_owned();
                let st_copy = app_state.clone();
                let url_copy = url.to_owned();
                let menu = ContextMenuBuilder::new("markdown-link-menu")
                    .item(
                        "md-link-open-web",
                        tr(locale, "Open in Web Tab", "在内置网页标签中打开"),
                        Some(LucideIcon::Globe),
                        move |_, cx| {
                            st_web.update(cx, |s, cx| {
                                let _ = s
                                    .store
                                    .open_web_url(&url_web, OpenWebTabMode::ReuseMatchingUrl);
                                cx.notify();
                            });
                        },
                    )
                    .item(
                        "md-link-open-system",
                        tr(locale, "Open in System Browser", "在系统浏览器中打开"),
                        Some(LucideIcon::ExternalLink),
                        move |_, cx| {
                            cx.open_url(&url_sys);
                        },
                    )
                    .separator()
                    .item(
                        "md-link-copy",
                        tr(locale, "Copy URL", "复制链接"),
                        Some(LucideIcon::Copy),
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                            st_copy.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied URL", "已复制链接"),
                                    None,
                                );
                                cx.notify();
                            });
                        },
                    );
                open_context_menu(app_state, ev.position(), menu, window, cx);
                return;
            }
            if mouse.up.button == MouseButton::Middle
                || (mouse.up.button == MouseButton::Left
                    && (ev.modifiers().platform || ev.modifiers().control))
            {
                cx.open_url(url);
                return;
            }
        }
        app_state.update(cx, |s, cx| {
            let _ = s
                .store
                .open_web_url(url, OpenWebTabMode::ReuseMatchingUrl);
            cx.notify();
        });
        return;
    }

    if !url.trim_start().to_ascii_lowercase().starts_with("javascript:")
        && !url.trim_start().to_ascii_lowercase().starts_with("data:")
        && !url.trim_start().to_ascii_lowercase().starts_with("vbscript:")
    {
        cx.open_url(url);
    }
}
