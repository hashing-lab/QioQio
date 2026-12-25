//! Shared syntax-highlighted selectable code blocks with soft-wrap-aware line gutters.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::{
    CodeBlock as BaseCodeBlock, TextView as BaseTextView, TextViewStyle as BaseTextViewStyle,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AlignItems, AnyElement, App, Bounds, ClipboardItem, DefiniteLength, Display, Element,
    ElementId, Entity, FlexDirection, FontStyle, GlobalElementId, HighlightStyle, Hsla,
    InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, Length, ParentElement as _,
    Pixels, ShapedLine, SharedString, Size, StatefulInteractiveElement as _, Style,
    StyleRefinement, Styled as _, TextAlign, Window, div, point, px, relative,
};

use crate::domain::ToastLevel;
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::syntax::{
    LanguageRegistry, SyntaxHighlighter, TokenScope, global_highlighter, wrap_in_markdown_fence,
};
use crate::state::AppState;
use crate::theme::{CodeThemeId, CodeThemePalette, DesktopPalette};

type SharedCodeHighlighterFn =
    Arc<dyn Fn(&BaseCodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync>;

/// Returns a cached GPUI `BaseCodeBlock` highlighter closure backed by the shared
/// `global_highlighter()` singleton and bounded cache (no per-frame parser allocation).
pub(crate) fn cached_code_highlighter(
    theme: CodeThemePalette,
    language: &str,
) -> SharedCodeHighlighterFn {
    static CACHE: OnceLock<Mutex<HashMap<(CodeThemeId, String), SharedCodeHighlighterFn>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let lang_key = language.trim().to_ascii_lowercase();
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((theme.id, lang_key.clone()))
        .or_insert_with(|| {
            Arc::new(move |block: &BaseCodeBlock| {
                let code = block.code();
                global_highlighter()
                    .highlight_byte_ranges(&lang_key, code.as_ref())
                    .into_iter()
                    .map(|(range, scope)| {
                        let font_style = if matches!(scope, TokenScope::Comment | TokenScope::Null)
                        {
                            Some(FontStyle::Italic)
                        } else {
                            None
                        };
                        (
                            range,
                            HighlightStyle {
                                color: Some(theme.color(scope)),
                                font_style,
                                ..Default::default()
                            },
                        )
                    })
                    .collect()
            })
        })
        .clone()
}

struct WrappedGutterPrepaint {
    gutter_bounds: Bounds<Pixels>,
    code_top: Pixels,
    line_height: Pixels,
    visible_numbers: Vec<(Pixels, ShapedLine)>,
}

/// Lays out a non-selectable line-number gutter next to a soft-wrapping
/// `BaseTextView::markdown` code block and paints each logical line number at
/// the top visual row of its corresponding wrapped line.
struct WrappedCodeWithGutter {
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

        let line_height =
            window.pixel_snap(relative(1.65).to_pixels(self.font_size.into(), window.rem_size()));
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

fn build_code_text_el_inner(
    key: &str,
    language: &str,
    body: &str,
    palette: &DesktopPalette,
    custom_view: Option<BaseTextView>,
) -> AnyElement {
    let ct = palette.code_theme;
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
    let view = custom_view
        .unwrap_or_else(|| {
            BaseTextView::markdown(
                ElementId::Name(format!("code-sel-{key}").into()),
                wrap_in_markdown_fence(body),
            )
        })
        .selectable(true)
        .style(code_style)
        .shared_code_block_highlighter(hl);

    div()
        .id(ElementId::Name(format!("code-sel-wrap-{key}").into()))
        .flex_1()
        .min_w_0()
        .child(view)
        .test_support()
        .into_any_element()
}

fn build_code_text_el(key: &str, language: &str, body: &str, palette: &DesktopPalette) -> AnyElement {
    build_code_text_el_inner(key, language, body, palette, None)
}

/// Renders a selectable monospace code body using decoupled `tm-themes` syntax colors
/// alongside a non-selectable line-number gutter that tracks soft word-wrapping.
pub fn render_selectable_code_body(
    key: &str,
    language: &str,
    code: &str,
    palette: &DesktopPalette,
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
    let code_el = build_code_text_el(key, language, body, palette);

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

/// Renders a compact selectable syntax-highlighted code body without line-number gutters,
/// suited for short inline snippets (e.g., assistant `tool_calls` inside Request cards).
pub fn render_selectable_code_body_compact(
    key: &str,
    language: &str,
    code: &str,
    palette: &DesktopPalette,
) -> AnyElement {
    let body = code.strip_suffix('\n').unwrap_or(code);
    build_code_text_el(key, language, body, palette)
}

/// Renders a quiet, selectable monospace terminal snippet (command input or muted stdout/stderr)
/// with custom foreground color, scaled font size, and tighter terminal line height.
pub fn render_selectable_terminal_text(
    key: &str,
    language: &str,
    code: &str,
    fg: Hsla,
    font_size: Pixels,
    highlight: bool,
    palette: &DesktopPalette,
) -> AnyElement {
    let ct = palette.code_theme;
    let body = code.strip_suffix('\n').unwrap_or(code);
    let code_style = BaseTextViewStyle::default()
        .with_foreground(fg)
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
                .text_size(font_size)
                .line_height(gpui_kit::relative(1.5))
                .text_color(fg),
        );

    let mut view = BaseTextView::markdown(
        ElementId::Name(format!("code-sel-{key}").into()),
        wrap_in_markdown_fence(body),
    )
    .selectable(true)
    .style(code_style);
    if highlight && !language.trim().is_empty() {
        view = view.shared_code_block_highlighter(cached_code_highlighter(ct, language));
    }

    div()
        .id(ElementId::Name(format!("code-sel-wrap-{key}").into()))
        .flex_1()
        .min_w_0()
        .child(view)
        .test_support()
        .into_any_element()
}

/// Renders a polished `CodeThemePalette` card with header badge, optional extra actions,
/// copy button, and selectable highlighted body.
#[allow(clippy::too_many_arguments)]
pub fn render_code_card_with_header(
    app_state: &Entity<AppState>,
    key: &str,
    title: Option<&str>,
    language: &str,
    code: &str,
    copy_payload: Option<String>,
    accent_left: bool,
    show_line_numbers: bool,
    extra_header_controls: Option<AnyElement>,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let copy_code = copy_payload.unwrap_or_else(|| code.to_owned());
    let st_cp = app_state.clone();
    let ct = palette.code_theme;
    let header_muted = ct.fg.opacity(if ct.is_dark { 0.68 } else { 0.62 });
    let lang_badge = if language.trim().is_empty() {
        "Text"
    } else {
        LanguageRegistry::display_name(language)
    };

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_lg()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .when(accent_left, |el| {
            el.border_l_2().border_color(palette.accent)
        })
        .overflow_hidden()
        .child(
            h_flex()
                .min_h(px(32.0))
                .px_3p5()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Code)
                                .size(palette.icon(12.0))
                                .text_color(header_muted),
                        )
                        .when_some(title, |row, heading| {
                            row.child(
                                crate::ui::controls::inline_label(
                                    heading.to_owned(),
                                    palette.fonts.xs,
                                    palette,
                                )
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(ct.fg)
                                .truncate(),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(header_muted)
                                .child(lang_badge),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when_some(extra_header_controls, gpui_kit::ParentElement::child)
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("copy-code-{key}").into()))
                                .cursor_pointer()
                                .size(px(24.0))
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(ct.fg.opacity(0.08)))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(t(locale, UiText::ActionCopy)).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_code.clone(),
                                    ));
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
                                        .text_color(header_muted),
                                )
                                .test_support(),
                        ),
                ),
        )
        .child(
            v_flex()
                .id(ElementId::Name(format!("code-scroll-{key}").into()))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(if show_line_numbers {
                    render_selectable_code_body(key, language, code, palette)
                } else {
                    render_selectable_code_body_compact(key, language, code, palette)
                })
                .test_support(),
        )
        .into_any_element()
}

/// Standard fenced code block card used by Chat Markdown and Settings appearance preview.
pub fn render_treesitter_code_card(
    app_state: &Entity<AppState>,
    key: &str,
    language: &str,
    code: &str,
    _highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    render_code_card_with_header(
        app_state, key, None, language, code, None, false, true, None, palette, locale,
    )
}

/// Fenced code block card for Chat Markdown with `Ctrl+F` / `Cmd+F` search range highlights
/// and line-level reveal scrolling.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_treesitter_code_card_searchable(
    app_state: &Entity<AppState>,
    key: &str,
    language: &str,
    code: &str,
    search: Option<crate::ui::messages_timeline::thread_search::TextSearchHighlight<'_>>,
    scroll_handle: &gpui_kit::ScrollHandle,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let ct = palette.code_theme;
    let body = code.strip_suffix('\n').unwrap_or(code);
    let fenced = wrap_in_markdown_fence(body);
    let state = crate::ui::messages_timeline::thread_search::sync_text_view_search_highlights(
        &format!("code-sel-{key}"),
        &fenced,
        search,
        palette,
        window,
        cx,
    );
    let reveal_handler =
        crate::ui::messages_timeline::thread_search::make_reveal_scroll_handler(
            app_state.clone(),
            scroll_handle.clone(),
        );
    let code_el = build_code_text_el_inner(
        key,
        language,
        body,
        palette,
        Some(BaseTextView::new(&state).on_reveal(reveal_handler)),
    );
    let line_count = body.split('\n').count().max(1);
    let gutter_w = if line_count >= 1000 {
        36.0
    } else if line_count >= 100 {
        30.0
    } else {
        26.0
    };
    let wrapped_body = WrappedCodeWithGutter {
        gutter_w: px(gutter_w),
        gap: px(12.0),
        code_text: SharedString::from(body.to_owned()),
        mono_font_family: SharedString::from(palette.mono_font_family),
        font_size: palette.code_font_size,
        line_number_color: ct.line_number,
        code_el,
    }
    .into_any_element();

    let copy_code = code.to_owned();
    let st_cp = app_state.clone();
    let header_muted = ct.fg.opacity(if ct.is_dark { 0.68 } else { 0.62 });
    let lang_badge = if language.trim().is_empty() {
        "Text"
    } else {
        LanguageRegistry::display_name(language)
    };

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_lg()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .overflow_hidden()
        .child(
            h_flex()
                .min_h(px(32.0))
                .px_3p5()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(header_muted)
                                .child(lang_badge),
                        ),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("copy-code-{key}").into()))
                        .cursor_pointer()
                        .size(px(24.0))
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .hover(|s| s.bg(ct.fg.opacity(0.08)))
                        .tooltip(move |window, cx| {
                            Tooltip::new(t(locale, UiText::ActionCopy)).build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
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
                                .text_color(header_muted),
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
                .child(wrapped_body)
                .test_support(),
        )
        .into_any_element()
}
