//! Native, inert document previews shared by the file tab and attachment overlay.
//! No WebView, script host, file base URL, navigation or network-backed resources.
pub(super) mod content_fade;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, ImageSource, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use std::sync::Arc;

use super::controls::{ControlSize, SegmentedOption, segmented_control};
use super::messages_timeline::{CodeLineHighlight, render_selectable_code_body_with_highlight};
use crate::domain::ThreadId;
use crate::state::AppState;
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;

pub(super) struct DockDocumentMode {
    pub app: Entity<AppState>,
    pub thread: Option<ThreadId>,
    pub path: String,
}

#[derive(IntoElement)]
pub(super) struct DocumentPreview {
    pub dock: Option<(String, bool)>,
    pub dock_mode: Option<DockDocumentMode>,
    pub actions: Option<gpui_kit::AnyElement>,
    pub surface: &'static str,
    pub path: String,
    pub ext: String,
    pub content: String,
    pub truncated: bool,
    pub locale: Locale,
    pub palette: DesktopPalette,
}

impl RenderOnce for DocumentPreview {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            dock,
            dock_mode,
            surface,
            actions,
            path,
            ext,
            content,
            truncated,
            locale,
            palette,
        } = self;
        let id = |part: &str| ElementId::Name(format!("{surface}-preview-{part}").into());
        let document = id(&format!("path:{path}"));
        let html = matches!(ext.as_str(), "htm" | "html");
        let rich = html || matches!(ext.as_str(), "md" | "markdown" | "mdown");
        // Keep pathological nesting out of the recursive document renderer.
        // Source remains usable even when a file is too complex to preview.
        let limited = rich
            && (content.matches('<').count() > 512
                || content
                    .lines()
                    .any(|line| line.bytes().filter(|b| *b == b'>').count() > 128));
        let state = window.use_keyed_state((document.clone(), "render"), cx, |_, _| true);
        let prefers_rendered = dock_mode.as_ref().map_or_else(
            || *state.read(cx),
            |tab| !tab.app.read(cx).store.dock_file_prefers_source(&tab.path),
        );
        let rendered = rich && !limited && prefers_rendered;
        // Open dock tabs outlive the mounted preview. Attachments still keep
        // their handle only while the lightbox is mounted.
        let source_scroll = dock_mode.as_ref()
            .and_then(|tab| tab.app.read(cx).store.dock_file_source_scroll(&tab.path))
            .unwrap_or_else(|| {
                window
                    .use_keyed_state((document.clone(), "source-offset"), cx, |_, _| {
                        gpui_kit::ScrollHandle::default()
                    })
                    .read(cx)
                    .clone()
            });
        let rendered_scroll = dock_mode.as_ref().and_then(|tab| {
            tab.app.read(cx).store.dock_file_rendered_scroll(&tab.path)
        });
        let highlight_ranges = dock_mode
            .as_ref()
            .map(|tab| tab.app.read(cx).store.dock_file_highlight_lines(&tab.path))
            .unwrap_or_default();
        let scroll_target = dock_mode
            .as_ref()
            .and_then(|tab| tab.app.read(cx).store.dock_file_scroll_target(&tab.path));
        let applied_scroll_gen =
            window.use_keyed_state((document.clone(), "jump-gen"), cx, |_, _| 0u64);
        let line_badge_label = format_highlight_line_ranges(&highlight_ranges);
        let line_badge = if !rendered
            && let Some(label) = line_badge_label
            && let Some(tab) = dock_mode.as_ref()
        {
            let app_jump = tab.app.clone();
            let thread_jump = tab.thread.clone();
            let path_jump = tab.path.clone();
            let accent = palette.markdown_link_fg();
            let badge_tip = tr(
                locale,
                "Jump to highlighted lines",
                "定位到高亮行",
            );
            Some(
                h_flex()
                    .id(id("line-badge"))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(accent.opacity(if palette.is_dark { 0.18 } else { 0.12 }))
                    .border_1()
                    .border_color(accent.opacity(0.35))
                    .hover(move |s| {
                        s.bg(accent.opacity(if palette.is_dark { 0.26 } else { 0.18 }))
                    })
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(badge_tip).build(window, cx)
                    })
                    .on_click(move |_, window, cx| {
                        app_jump.update(cx, |app, cx| {
                            if app.store.active_thread_id == thread_jump {
                                app.store.trigger_dock_file_scroll_to_highlight(&path_jump);
                                cx.notify();
                            }
                        });
                        window.refresh();
                    })
                    .child(
                        div()
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(accent)
                            .child(label),
                    )
                    .test_support()
                    .into_any_element(),
            )
        } else {
            None
        };
        let (dock_round_bl, dock_round_br, modal_inner_r) = match (&dock, &dock_mode) {
            (Some((_, expanded)), Some(dm)) => {
                let sidebar_open = dm.app.read(cx).store.sidebar_open;
                (*expanded && !sidebar_open, true, None)
            }
            (Some(_), None) => (false, true, None),
            (None, _) => (
                false,
                false,
                Some(gpui_kit::px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS)),
            ),
        };
        let mut panel = v_flex()
            .w_full()
            .min_w_0()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(if rendered {
                palette.bg_canvas
            } else {
                palette.code_theme.bg
            });
        panel = if let Some(inner_r) = modal_inner_r {
            panel.rounded_bl(inner_r).rounded_br(inner_r)
        } else {
            crate::ui::controls::round_window_bottom_corners(
                panel,
                dock_round_bl,
                dock_round_br,
                window,
                cx,
            )
        };
        let selector = if rich && !limited {
            let options = vec![
                SegmentedOption {
                    id: id("rendered"),
                    label: tr(locale, "Preview", "预览").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: id("source"),
                    label: tr(locale, "Source", "源码").into(),
                    icon: None,
                },
            ];
            Some(segmented_control(
                id("mode"),
                options,
                usize::from(!rendered),
                ControlSize::Compact,
                &palette,
                move |index, window, cx| {
                    if let Some(tab) = &dock_mode {
                        tab.app.update(cx, |app, cx| {
                            if app.store.active_thread_id == tab.thread {
                                app.store.set_dock_file_prefers_source(&tab.path, index != 0);
                                cx.notify();
                            }
                        });
                    } else {
                        state.update(cx, |view, cx| {
                            *view = index == 0;
                            cx.notify();
                        });
                    }
                    window.refresh();
                },
            ))
        } else {
            None
        };
        if selector.is_some() || actions.is_some() || line_badge.is_some() {
            let detail = if rendered && html {
                tr(locale, "Static HTML", "静态 HTML").to_owned()
            } else if selector.is_none() {
                let format = if ext.is_empty() {
                    "TXT".to_owned()
                } else {
                    ext.to_ascii_uppercase()
                };
                let count = content.lines().count();
                let more = if truncated { "+" } else { "" };
                match locale {
                    Locale::ZhCn => format!("{format} · {count}{more} 行"),
                    Locale::EnUs => format!("{format} · {count}{more} lines"),
                }
            } else {
                String::new()
            };
            panel = panel.child(preview_toolbar_with_badge(
                id("toolbar"),
                selector,
                detail,
                line_badge,
                actions,
                &palette,
            ));
        }
        let loaded_bytes = content.len() as u64;
        let loaded_lines = content.lines().count();
        let body = if rendered {
            let view = if html {
                TextView::html((document.clone(), "html"), content)
            } else {
                let pal = palette;
                let tbl_scope = format!("{surface}-doc-md");
                TextView::markdown((document.clone(), "markdown"), content)
                    .style(crate::ui::messages_timeline::code_block::markdown_text_view_style(&palette))
                    .inline_code_style(
                        crate::ui::messages_timeline::code_block::markdown_inline_code_refinement(
                            palette.fonts.body,
                            &palette,
                        ),
                    )
                    .blockquote_style(
                        crate::ui::messages_timeline::code_block::markdown_blockquote_refinement(&palette),
                    )
                    .line_height(gpui_kit::relative(1.58))
                    .table_actions(move |table, window, cx| {
                        crate::ui::messages_timeline::table_scroll::render_markdown_table_footer(
                            &tbl_scope, table, None, &pal, window, cx,
                        )
                    })
            };
            let view = view
                .selectable(true)
                // Authoritative for drawing *and* intrinsic-size queries, including data URLs.
                .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                .link(|_, _| None)
                .on_link_click(|_, _, _, _| {});
            let content = div()
                .id(id("document"))
                .w_full()
                .min_w_0()
                .when(rendered_scroll.is_some(), gpui_kit::Styled::flex_shrink_0)
                .text_color(if html {
                    palette.text_primary
                } else {
                    palette.prose_body_fg()
                })
                .text_size(if html { palette.fonts.sm } else { palette.fonts.body })
                .child(view)
                .test_support();
            let area = v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .p_4()
                .child(content);
            if let Some(scroll) = rendered_scroll {
                v_flex()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        area.id((document, "rich-scroll"))
                            .overflow_y_scroll()
                            .track_scroll(&scroll),
                    )
                    .vertical_scrollbar(&scroll)
                    .into_any_element()
            } else {
                area.overflow_y_scrollbar()
                    .id((document, "rich-scroll"))
                    .into_any_element()
            }
        } else {
            // Soft-wrap source lines inside the preview viewport so narrow dock panels never clip
            // long statements while `WrappedCodeWithGutter` keeps real file line numbers aligned,
            // highlights targeted line ranges, and auto-scrolls on link jump.
            let key = format!("{surface}-preview");
            let highlight = (!highlight_ranges.is_empty()).then(|| {
                let accent = palette.markdown_link_fg();
                CodeLineHighlight {
                    ranges: highlight_ranges,
                    scroll_target,
                    scroll_handle: Some(source_scroll.clone()),
                    applied_scroll_gen: Some(applied_scroll_gen),
                    bg: accent.opacity(if palette.code_theme.is_dark { 0.18 } else { 0.12 }),
                    accent_bar: accent,
                    line_number_fg: accent,
                }
            });
            let wrapped = v_flex()
                .id(id("source-body"))
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .p_3()
                .child(render_selectable_code_body_with_highlight(
                    &key,
                    &ext,
                    &content,
                    highlight,
                    &palette,
                ))
                .test_support();
            v_flex()
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(
                    v_flex()
                        .id((document, "source-scroll"))
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(&source_scroll)
                        .child(wrapped),
                )
                .vertical_scrollbar(&source_scroll)
                .into_any_element()
        };
        panel = match dock {
            Some((path, expanded)) => panel.child(
                content_fade::Content::File {
                    path,
                    rendered,
                    expanded,
                }
                .fade(body),
            ),
            None if rich && !limited => {
                panel.child(content_fade::Content::Attachment { rendered }.fade(body))
            }
            None => panel.child(body),
        };
        panel.when(truncated || limited, |this| {
            let notice = div()
                .id(id("notice"))
                .px_3()
                .py_1p5()
                .flex_shrink_0()
                .bg(palette.bg_surface)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted);
            let notice = if let Some(inner_r) = modal_inner_r {
                notice.rounded_bl(inner_r).rounded_br(inner_r)
            } else {
                crate::ui::controls::round_window_bottom_corners(
                    notice,
                    dock_round_bl,
                    dock_round_br,
                    window,
                    cx,
                )
            };
            this.child(
                notice
                    .child(match (limited, truncated) {
                        (true, true) => tr(
                            locale,
                            "Complex document · truncated source",
                            "文档较复杂，仅展示部分源码",
                        )
                        .to_owned(),
                        (true, _) => tr(
                            locale,
                            "Complex document · source only",
                            "文档较复杂，仅显示源码",
                        )
                        .to_owned(),
                        _ => {
                            let size_label =
                                crate::ui::composer::attachments::format_file_size(loaded_bytes);
                            match locale {
                                Locale::EnUs => format!(
                                    "Preview truncated at {size_label} ({loaded_lines} lines shown)"
                                ),
                                Locale::ZhCn => format!(
                                    "预览已截断，当前显示前 {size_label}（共 {loaded_lines} 行）"
                                ),
                            }
                        }
                    })
                    .test_support(),
            )
        })
    }
}

fn format_highlight_line_ranges(ranges: &[std::ops::RangeInclusive<usize>]) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    let parts: Vec<String> = ranges
        .iter()
        .map(|r| {
            if r.start() == r.end() {
                format!("L{}", r.start())
            } else {
                format!("L{}-{}", r.start(), r.end())
            }
        })
        .collect();
    Some(parts.join(", "))
}

/// In the dock, the active tab already carries the file name and path tooltip.
/// Keep the format or view selector and the file actions in one compact row.
pub(super) fn preview_toolbar(
    id: impl Into<ElementId>,
    selector: Option<gpui_kit::AnyElement>,
    detail: String,
    actions: Option<gpui_kit::AnyElement>,
    palette: &DesktopPalette,
) -> impl IntoElement {
    preview_toolbar_with_badge(id, selector, detail, None, actions, palette)
}

fn preview_toolbar_with_badge(
    id: impl Into<ElementId>,
    selector: Option<gpui_kit::AnyElement>,
    detail: String,
    badge: Option<gpui_kit::AnyElement>,
    actions: Option<gpui_kit::AnyElement>,
    palette: &DesktopPalette,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .items_center()
        .flex_shrink_0()
        .px_3()
        .py_1()
        .gap_2()
        .bg(palette.bg_canvas)
        .children(selector)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(detail),
                )
                .children(badge),
        )
        .children(actions)
        .test_support()
}
