use super::*;

pub(super) fn markdown_text_view_style(palette: &T3Palette) -> TextViewStyle {
    let mut table = StyleRefinement::default().rounded_lg().border_color(palette.border_subtle);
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
pub(super) fn render_selectable_markdown_chunk(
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

type SharedCodeHighlighterFn =
    Arc<dyn Fn(&BaseCodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync>;

pub(super) fn cached_code_highlighter(theme: CodeThemePalette, language: &str) -> SharedCodeHighlighterFn {
    static CACHE: OnceLock<Mutex<HashMap<(CodeThemeId, String), SharedCodeHighlighterFn>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let lang_key = language.trim().to_ascii_lowercase();
    let mut guard = map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((theme.id, lang_key.clone()))
        .or_insert_with(|| {
            Arc::new(move |block: &BaseCodeBlock| {
                let code = block.code();
                SyntaxHighlighter::new()
                    .highlight_byte_ranges(&lang_key, code.as_ref())
                    .into_iter()
                    .map(|(range, scope)| {
                        (
                            range,
                            HighlightStyle {
                                color: Some(theme.color(scope)),
                                ..Default::default()
                            },
                        )
                    })
                    .collect()
            })
        })
        .clone()
}

pub(super) struct WrappedGutterPrepaint {
    gutter_bounds: Bounds<Pixels>,
    code_top: Pixels,
    line_height: Pixels,
    visible_numbers: Vec<(Pixels, ShapedLine)>,
}

/// Lays out a non-selectable line-number gutter next to a soft-wrapping
/// `BaseTextView::markdown` code block and paints each logical line number at
/// the top visual row of its corresponding wrapped line.
pub(super) struct WrappedCodeWithGutter {
    gutter_w: Pixels,
    gap: Pixels,
    code_text: SharedString,
    mono_font_family: SharedString,
    font_size: Pixels,
    line_number_color: Hsla,
    code_el: AnyElement,
}

impl Element for WrappedCodeWithGutter {
    type RequestLayoutState = (LayoutId, LayoutId);
    type PrepaintState = WrappedGutterPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let gutter_layout_id = window.request_layout(
            Style {
                size: Size {
                    width: Length::Definite(DefiniteLength::Absolute(self.gutter_w.into())),
                    height: Length::Auto,
                },
                flex_shrink: 0.0,
                ..Default::default()
            },
            [],
            cx,
        );
        let code_layout_id = self.code_el.request_layout(window, cx);
        let row_layout_id = window.request_layout(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: Some(AlignItems::Stretch),
                size: Size {
                    width: relative(1.0).into(),
                    height: Length::Auto,
                },
                min_size: Size {
                    width: px(0.0).into(),
                    height: Length::Auto,
                },
                gap: Size {
                    width: self.gap.into(),
                    height: px(0.0).into(),
                },
                ..Default::default()
            },
            [gutter_layout_id, code_layout_id],
            cx,
        );
        (row_layout_id, (gutter_layout_id, code_layout_id))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (gutter_layout_id, code_layout_id): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let gutter_bounds = window.layout_bounds(*gutter_layout_id);
        let code_bounds = window.layout_bounds(*code_layout_id);
        self.code_el.prepaint(window, cx);

        let line_height = window
            .pixel_snap(relative(1.65).to_pixels(self.font_size.into(), window.rem_size()));
        let mut ts = window.text_style();
        ts.font_family = self.mono_font_family.clone();
        ts.font_size = self.font_size.into();
        ts.line_height = relative(1.65);
        ts.color = self.line_number_color;

        let clip = window.content_mask().bounds;
        let wrap_width = (code_bounds.size.width > px(1.0)).then_some(code_bounds.size.width);
        let mut visible_numbers = Vec::new();
        let text_system = window.text_system().clone();

        if self.code_text.is_empty() {
            let line_top = code_bounds.top();
            if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                let label: SharedString = "1".into();
                let shaped = text_system.shape_line(
                    label.clone(),
                    self.font_size,
                    &[ts.to_run(label.len())],
                    None,
                );
                visible_numbers.push((px(0.0), shaped));
            }
        } else if let Ok(wrapped_lines) = text_system.shape_text(
            self.code_text.clone(),
            self.font_size,
            &[ts.to_run(self.code_text.len())],
            wrap_width,
            None,
        ) {
            let mut y_offset = px(0.0);
            for (idx, wrapped) in wrapped_lines.into_iter().enumerate() {
                let line_top = code_bounds.top() + y_offset;
                if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                    let label: SharedString = format!("{}", idx + 1).into();
                    let shaped = text_system.shape_line(
                        label.clone(),
                        self.font_size,
                        &[ts.to_run(label.len())],
                        None,
                    );
                    visible_numbers.push((y_offset, shaped));
                }
                y_offset += line_height * (wrapped.wrap_boundaries().len() + 1) as f32;
            }
        } else {
            let mut y_offset = px(0.0);
            for (idx, _) in self.code_text.split('\n').enumerate() {
                let line_top = code_bounds.top() + y_offset;
                if line_top + line_height >= clip.top() && line_top <= clip.bottom() {
                    let label: SharedString = format!("{}", idx + 1).into();
                    let shaped = text_system.shape_line(
                        label.clone(),
                        self.font_size,
                        &[ts.to_run(label.len())],
                        None,
                    );
                    visible_numbers.push((y_offset, shaped));
                }
                y_offset += line_height;
            }
        }

        WrappedGutterPrepaint {
            gutter_bounds,
            code_top: code_bounds.top(),
            line_height,
            visible_numbers,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (y_offset, shaped) in &prepaint.visible_numbers {
            _ = shaped.paint(
                point(prepaint.gutter_bounds.left(), prepaint.code_top + *y_offset),
                prepaint.line_height,
                TextAlign::Right,
                Some(prepaint.gutter_bounds.size.width),
                window,
                cx,
            );
        }
        self.code_el.paint(window, cx);
    }
}

/// Renders a selectable monospace code body using decoupled `tm-themes` syntax colors
/// alongside a non-selectable line-number gutter that tracks soft word-wrapping.
pub fn render_selectable_code_body(
    key: &str,
    language: &str,
    code: &str,
    palette: &T3Palette,
) -> AnyElement {
    let ct = palette.code_theme;
    let body = code.strip_suffix('\n').unwrap_or(code);
    let line_count = body.split('\n').count().max(1);
    let gutter_w = if line_count >= 1000 {
        36.0
    } else if line_count >= 100 {
        30.0
    } else {
        26.0
    };

    let code_style = BaseTextViewStyle::default()
        .with_foreground(ct.fg)
        .with_selection(palette.accent.opacity(if ct.is_dark { 0.34 } else { 0.22 }))
        .with_code_background(gpui_kit::transparent_black())
        .with_border(gpui_kit::transparent_black())
        .with_paragraph_gap(gpui_kit::rems(0.0))
        .with_code_block(
            StyleRefinement::default()
                .p_0()
                .border_0()
                .bg(gpui_kit::transparent_black())
                .font_family(palette.mono_font_family)
                .text_size(palette.code_font_size)
                .line_height(gpui_kit::relative(1.65))
                .text_color(ct.fg),
        );
    let hl = cached_code_highlighter(ct, language);

    let code_el = div()
        .id(ElementId::Name(format!("code-sel-wrap-{key}").into()))
        .flex_1()
        .min_w_0()
        .child(
            BaseTextView::markdown(
                ElementId::Name(format!("code-sel-{key}").into()),
                wrap_in_markdown_fence(body),
            )
            .selectable(true)
            .style(code_style)
            .shared_code_block_highlighter(hl),
        )
        .test_support()
        .into_any_element();

    WrappedCodeWithGutter {
        gutter_w: px(gutter_w),
        gap: px(12.0),
        code_text: SharedString::from(body.to_owned()),
        mono_font_family: SharedString::from(palette.mono_font_family),
        font_size: palette.code_font_size,
        line_number_color: ct.line_number,
        code_el,
    }
    .into_any_element()
}

pub fn render_treesitter_code_card(
    app_state: &Entity<AppState>,
    key: &str,
    language: &str,
    code: &str,
    _highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> AnyElement {
    let copy_code = code.to_owned();
    let st_cp = app_state.clone();
    let lang_label = if language.trim().is_empty() {
        "text".to_owned()
    } else {
        language.to_owned()
    };
    let ct = palette.code_theme;

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .when(!palette.is_dark, gpui_kit::Styled::shadow_xs)
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(32.0))
                .px_3p5()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Code)
                                .size(palette.icon(12.0))
                                .text_color(ct.line_number),
                        )
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(ct.line_number)
                                .child(lang_label),
                        ),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("copy-code-{key}").into()))
                        .cursor_pointer()
                        .h(px(22.0))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(ct.fg.opacity(0.08)))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_code.clone()));
                            st_cp.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied code", "已复制代码"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(palette.icon(11.5))
                                .text_color(ct.line_number),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(ct.line_number)
                                .child(t(locale, UiText::ActionCopy)),
                        )
                        .test_support(),
                ),
        )
        .child(
            v_flex()
                .id(ElementId::Name(format!("code-scroll-{key}").into()))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(render_selectable_code_body(key, language, code, palette))
                .test_support(),
        )
        .into_any_element()
}
