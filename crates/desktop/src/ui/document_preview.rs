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
    RenderOnce, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use std::sync::Arc;

use super::controls::{ControlSize, SegmentedOption, segmented_control};
use super::messages_timeline::render_selectable_code_body;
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
        if selector.is_some() || actions.is_some() {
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
            panel = panel.child(preview_toolbar(
                id("toolbar"),
                selector,
                detail,
                actions,
                &palette,
            ));
        }
        let body = if rendered {
            let view = if html {
                TextView::html((document.clone(), "html"), content)
            } else {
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
            // Keep normal source unwrapped. Wrap exceptionally long/minified
            // lines at a bounded width so the layout stays within GPU limits.
            let columns = content
                .lines()
                .map(|line| {
                    line.chars()
                        .map(|c| match c {
                            '\t' => 4,
                            c if c.is_ascii() => 1,
                            _ => 2,
                        })
                        .sum::<usize>()
                })
                .max()
                .unwrap_or(0)
                .min(1024);
            let width = palette.code_font_size * (columns as f32 * 0.62) + px(48.);
            let key = format!("{surface}-preview");
            super::preview_scroll::code_viewport_with_handle(
                (document, "source-scroll"),
                &palette,
                true,
                v_flex().min_w_full().flex_none().p_3().child(
                    div()
                        .id(id("source-body"))
                        .w(width)
                        .min_w_full()
                        .flex_shrink_0()
                        .child(render_selectable_code_body(&key, &ext, &content, &palette))
                        .test_support(),
                ),
                Some(source_scroll),
            )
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
            this.child(
                div()
                    .id(id("notice"))
                    .px_3()
                    .py_1p5()
                    .flex_shrink_0()
                    .bg(palette.bg_surface)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(match (limited, truncated) {
                        (true, true) => tr(
                            locale,
                            "Complex document · truncated source",
                            "文档较复杂，仅展示部分源码",
                        ),
                        (true, _) => tr(
                            locale,
                            "Complex document · source only",
                            "文档较复杂，仅显示源码",
                        ),
                        _ => tr(
                            locale,
                            "Preview limited to 64 KB or 400 lines",
                            "仅预览前 64 KB 或 400 行",
                        ),
                    })
                    .test_support(),
            )
        })
    }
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
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(detail),
        )
        .children(actions)
        .test_support()
}
