//! Shared syntax-highlighted selectable code blocks with soft-wrap-aware line gutters.

use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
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
    ElementId, Entity, FlexDirection, FontStyle, FontWeight, GlobalElementId, HighlightStyle, Hsla,
    InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, Length, ParentElement as _,
    Pixels, ScrollHandle, ShapedLine, SharedString, Size, StatefulInteractiveElement as _, Style,
    StyleRefinement, Styled as _, TextAlign, Window, div, fill, point, px, relative, size,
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

/// Line-range highlight and one-shot auto-scroll configuration for [`render_selectable_code_body_with_highlight`].
#[derive(Clone)]
pub struct CodeLineHighlight {
    pub ranges: Vec<RangeInclusive<usize>>,
    pub scroll_target: Option<(usize, u64)>,
    pub scroll_handle: Option<ScrollHandle>,
    pub applied_scroll_gen: Option<Entity<u64>>,
    pub bg: Hsla,
    pub accent_bar: Hsla,
    pub line_number_fg: Hsla,
}

impl CodeLineHighlight {
    fn contains_line(&self, line_num: usize) -> bool {
        self.ranges.iter().any(|r| r.contains(&line_num))
    }
}

struct WrappedGutterPrepaint {
    gutter_bounds: Bounds<Pixels>,
    code_bounds: Bounds<Pixels>,
    line_height: Pixels,
    visible_numbers: Vec<(Pixels, ShapedLine)>,
    highlighted_bands: Vec<(Pixels, Pixels)>,
    highlight_colors: Option<(Hsla, Hsla)>,
}

/// Lays out a non-selectable line-number gutter next to a soft-wrapping
/// `BaseTextView::markdown` code block, paints optional highlighted line bands,
/// and paints each logical line number at the top visual row of its wrapped line.
struct WrappedCodeWithGutter {
    gutter_w: Pixels,
    gap: Pixels,
    code_text: SharedString,
    mono_font_family: SharedString,
    font_size: Pixels,
    line_number_color: Hsla,
    highlight: Option<CodeLineHighlight>,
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
        let mut highlighted_bands = Vec::new();
        let mut target_y_offset: Option<Pixels> = None;
        let text_system = window.text_system().clone();
        let target_line = self
            .highlight
            .as_ref()
            .and_then(|h| h.scroll_target.map(|(line, _)| line));
        let mut ts_hl = ts.clone();
        if let Some(hl) = &self.highlight {
            ts_hl.color = hl.line_number_fg;
            ts_hl.font_weight = FontWeight::SEMIBOLD;
        }

        let mut push_line = |line_num: usize, y_off: Pixels, visual_h: Pixels| {
            if target_line == Some(line_num) && target_y_offset.is_none() {
                target_y_offset = Some(y_off);
            }
            let is_hl = self
                .highlight
                .as_ref()
                .is_some_and(|h| h.contains_line(line_num));
            let line_top = code_bounds.top() + y_off;
            if line_top + visual_h >= clip.top() && line_top <= clip.bottom() {
                if is_hl {
                    highlighted_bands.push((y_off, visual_h));
                }
                let label: SharedString = format!("{line_num}").into();
                let style = if is_hl { &ts_hl } else { &ts };
                let shaped = text_system.shape_line(
                    label.clone(),
                    self.font_size,
                    &[style.to_run(label.len())],
                    None,
                );
                visible_numbers.push((y_off, shaped));
            }
        };

        let total_h = if self.code_text.is_empty() {
            push_line(1, px(0.0), line_height);
            line_height
        } else if let Ok(wrapped_lines) = text_system.shape_text(
            self.code_text.clone(),
            self.font_size,
            &[ts.to_run(self.code_text.len())],
            wrap_width,
            None,
        ) {
            let mut y_offset = px(0.0);
            for (idx, wrapped) in wrapped_lines.into_iter().enumerate() {
                let visual_h = line_height * (wrapped.wrap_boundaries().len() + 1) as f32;
                push_line(idx + 1, y_offset, visual_h);
                y_offset += visual_h;
            }
            y_offset
        } else {
            let mut y_offset = px(0.0);
            for (idx, _) in self.code_text.split('\n').enumerate() {
                push_line(idx + 1, y_offset, line_height);
                y_offset += line_height;
            }
            y_offset
        };

        let min_ready_h = (f32::from(total_h) * 0.88).max(f32::from(line_height));
        if let Some(hl) = &self.highlight
            && let Some((_, scroll_gen)) = hl.scroll_target
            && let (Some(scroll), Some(applied)) = (&hl.scroll_handle, &hl.applied_scroll_gen)
            && *applied.read(cx) != scroll_gen
            && f32::from(code_bounds.size.height) >= min_ready_h
        {
            let y_px = target_y_offset.unwrap_or_else(|| (total_h - line_height).max(px(0.0)));
            let content_h = f32::from(total_h) + 24.0;
            let scroll = scroll.clone();
            let applied = applied.clone();
            // Defer until after the enclosing `track_scroll` finishes prepaint so it has
            // finalized `bounds()` and `max_offset()` and won't overwrite our new offset.
            window.defer(cx, move |window, cx| {
                if *applied.read(cx) == scroll_gen {
                    return;
                }
                let vp_h = f32::from(scroll.bounds().size.height);
                if vp_h <= 1.0 {
                    window.refresh();
                    return;
                }
                let max_y = f32::from(scroll.max_offset().y);
                let expected_max_y = (content_h * 0.88 - vp_h).max(0.0);
                if expected_max_y > 2.0 && max_y < expected_max_y {
                    window.refresh();
                    return;
                }
                let desired = (f32::from(y_px) + 12.0 - vp_h * 0.28).max(0.0);
                let clamped = if max_y > 0.0 {
                    desired.min(max_y)
                } else {
                    0.0
                };
                scroll.set_offset(point(px(0.0), px(-clamped)));
                applied.update(cx, |saved, _| *saved = scroll_gen);
                window.refresh();
            });
        }

        WrappedGutterPrepaint {
            gutter_bounds,
            code_bounds,
            line_height,
            visible_numbers,
            highlighted_bands,
            highlight_colors: self.highlight.as_ref().map(|h| (h.bg, h.accent_bar)),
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
        if let Some((bg_color, bar_color)) = prepaint.highlight_colors {
            let band_left = prepaint.gutter_bounds.left() - px(12.0);
            let band_right = prepaint.code_bounds.right() + px(12.0);
            let band_w = (band_right - band_left).max(px(0.0));
            for (y_offset, visual_h) in &prepaint.highlighted_bands {
                let y = prepaint.code_bounds.top() + *y_offset;
                window.paint_quad(fill(
                    Bounds::new(point(band_left, y), size(band_w, *visual_h)),
                    bg_color,
                ));
                window.paint_quad(fill(
                    Bounds::new(point(band_left, y), size(px(3.0), *visual_h)),
                    bar_color,
                ));
            }
        }
        for (y_offset, shaped) in &prepaint.visible_numbers {
            _ = shaped.paint(
                point(
                    prepaint.gutter_bounds.left(),
                    prepaint.code_bounds.top() + *y_offset,
                ),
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
    render_selectable_code_body_with_highlight(key, language, code, None, palette)
}

/// Renders a selectable syntax-highlighted code body with soft-wrap-aware line numbers,
/// optional highlighted line bands + left accent bar, and one-shot auto-scroll to a target line.
pub fn render_selectable_code_body_with_highlight(
    key: &str,
    language: &str,
    code: &str,
    highlight: Option<CodeLineHighlight>,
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
        highlight,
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
    let save_code = code.to_owned();
    let save_lang = language.to_owned();
    let show_save_asset = !key.starts_with("asset-")
        && !key.starts_with("settings-")
        && !key.starts_with("appearance-")
        && !key.starts_with("theme-")
        && !key.starts_with("file-preview-");
    let st_cp = app_state.clone();
    let st_save = app_state.clone();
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
                        .when(show_save_asset, |row| {
                            let code_for_asset = save_code.clone();
                            let lang_for_asset = save_lang.clone();
                            let st_asset = st_save.clone();
                            row.child(
                                h_flex()
                                    .id(ElementId::Name(format!("save-asset-code-{key}").into()))
                                    .cursor_pointer()
                                    .size(px(24.0))
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .hover(|s| s.bg(ct.fg.opacity(0.08)))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tr(
                                            locale,
                                            "Save snippet to Assets",
                                            "保存代码片段到资产",
                                        ))
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let lang = lang_for_asset.clone();
                                        let snippet = code_for_asset.clone();
                                        st_asset.update(cx, |s, cx| {
                                            let _ = s.store.save_chat_snippet_to_assets(&lang, &snippet);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Layers)
                                            .size(palette.icon(11.5))
                                            .text_color(header_muted),
                                    )
                                    .test_support(),
                            )
                        })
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
        app_state, key, None, language, code, None, false, false, None, palette, locale,
    )
}

/// Fenced code block card for Chat Markdown with `Ctrl+F` / `Cmd+F` search range highlights
/// and line-level reveal scrolling (without synthetic `1..N` gutter numbers that clash with
/// excerpted source snippets).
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

    let copy_code = code.to_owned();
    let save_code = code.to_owned();
    let save_lang = language.to_owned();
    let st_cp = app_state.clone();
    let st_save = app_state.clone();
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
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("save-asset-code-{key}").into()))
                                .cursor_pointer()
                                .size(px(24.0))
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(ct.fg.opacity(0.08)))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tr(
                                        locale,
                                        "Save snippet to Assets",
                                        "保存代码片段到资产",
                                    ))
                                    .build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let lang = save_lang.clone();
                                    let snippet = save_code.clone();
                                    st_save.update(cx, |s, cx| {
                                        let _ = s.store.save_chat_snippet_to_assets(&lang, &snippet);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Layers)
                                        .size(palette.icon(11.5))
                                        .text_color(header_muted),
                                )
                                .test_support(),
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
                ),
        )
        .child(
            v_flex()
                .id(ElementId::Name(format!("code-scroll-{key}").into()))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(code_el)
                .test_support(),
        )
        .into_any_element()
}
