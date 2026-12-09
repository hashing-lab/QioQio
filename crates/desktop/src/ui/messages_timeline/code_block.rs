//! Markdown prose styling helpers for `messages_timeline`.
//!
//! Shared selectable code blocks (`render_selectable_code_body`, `render_treesitter_code_card`)
//! now live in `crate::ui::code_view` and are re-exported from `messages_timeline::mod`.

use super::*;

pub(super) fn markdown_text_view_style(palette: &T3Palette) -> TextViewStyle {
    let mut table = StyleRefinement::default()
        .rounded_lg()
        .border_color(palette.border_subtle);
    table.overflow.x = Some(Overflow::Scroll);
    let table_head = StyleRefinement::default()
        .bg(palette.bg_surface)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(palette.text_primary);
    let table_cell = StyleRefinement::default().px_3().py_2();
    let mut style = TextViewStyle::default()
        .paragraph_gap(gpui_kit::rems(0.75))
        .table(table)
        .table_head(table_head)
        .table_cell(table_cell)
        .inline_code(HighlightStyle {
            background_color: Some(palette.bg_code_inline),
            color: Some(palette.text_primary),
            ..Default::default()
        });
    style.heading_base_font_size = palette.fonts.body;
    style.is_dark = palette.is_dark;
    style
}

pub(super) fn markdown_inline_code_refinement(palette: &T3Palette) -> StyleRefinement {
    StyleRefinement::default()
        .font_family(palette.mono_font_family)
        .bg(palette.bg_code_inline)
        .text_color(palette.text_primary)
        .border_1()
        .border_color(palette.border_subtle)
        .rounded_sm()
}

pub(super) fn markdown_blockquote_refinement(palette: &T3Palette) -> StyleRefinement {
    StyleRefinement::default()
        .border_l_2()
        .border_color(palette.border_focus)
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
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let st_tbl = app_state.clone();
    let pal = *palette;
    TextView::markdown(ElementId::Name(id.to_owned().into()), chunk)
        .selectable(true)
        .style(markdown_text_view_style(palette))
        .inline_code_style(markdown_inline_code_refinement(palette))
        .blockquote_style(markdown_blockquote_refinement(palette))
        .line_height(line_height)
        .text_size(font_size)
        .text_color(text_color)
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
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(tr(locale, "Copy table", "复制表格")),
                    )
                    .test_support(),
            )
        })
}
