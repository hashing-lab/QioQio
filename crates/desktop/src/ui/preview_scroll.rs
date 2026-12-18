//! Native scrollbars for code. The horizontal thumb remains discoverable at
//! rest, but GPUI Kit draws no track or hit area when the content fits.
use gpui_kit::base::InteractiveElementExt as _;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::theme::DesktopPalette;

#[derive(IntoElement)]
struct CodeViewport {
    id: ElementId,
    palette: DesktopPalette,
    document: bool,
    body: AnyElement,
    scroll: Option<ScrollHandle>,
}

pub(super) fn code_viewport(
    id: impl Into<ElementId>,
    palette: &DesktopPalette,
    document: bool,
    body: impl IntoElement,
) -> impl IntoElement {
    code_viewport_with_handle(id, palette, document, body, None)
}

pub(super) fn code_viewport_with_handle(
    id: impl Into<ElementId>,
    palette: &DesktopPalette,
    document: bool,
    body: impl IntoElement,
    scroll: Option<ScrollHandle>,
) -> impl IntoElement {
    CodeViewport {
        id: id.into(),
        palette: *palette,
        document,
        body: body.into_any_element(),
        scroll,
    }
}

impl RenderOnce for CodeViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            palette,
            document,
            body,
            scroll,
        } = self;
        let scroll = scroll.unwrap_or_else(|| {
            window
                .use_keyed_state((id.clone(), "offset"), cx, |_, _| ScrollHandle::default())
                .read(cx)
                .clone()
        });
        // Diff hunks scroll horizontally only: let normal wheel input bubble
        // to the outer changes list, not turn it into a horizontal gesture.
        let area = div()
            .id((id.clone(), "area"))
            .flex()
            .min_w_0()
            .w_full()
            .track_scroll(&scroll)
            .map(|el| {
                if document {
                    el.flex_1().min_h_0().overflow_scroll()
                } else {
                    el.overflow_x_scroll()
                }
            })
            .lock_scroll_axis()
            .child(body);
        let bar = Scrollbar::horizontal(&scroll)
            .id((id.clone(), "horizontal"))
            .mode(ScrollbarMode::Always)
            .viewport_from_layout()
            .styles(|s| {
                s.track(|t| {
                    t.width(px(11.))
                        .bg(gpui_kit::transparent_black())
                        .border_color(gpui_kit::transparent_black())
                })
                .thumb(|t| {
                    t.width(px(4.))
                        .radius(px(4.))
                        .bg(palette.text_muted.opacity(0.47))
                })
                .thumb_hover(|t| t.width(px(6.)).bg(palette.text_muted.opacity(0.78)))
                .thumb_active(|t| t.width(px(6.)).bg(palette.text_muted))
            });
        div()
            .id(id.clone())
            .relative()
            .flex()
            .flex_col()
            .min_w_0()
            .overflow_hidden()
            .map(|el| {
                if document {
                    el.w_full().flex_1().min_h_0()
                } else {
                    el.w_full()
                }
            })
            .child(area)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(bar)
                    .when(document, |overlay| {
                        overlay.child(
                            Scrollbar::vertical(&scroll)
                                .id((id, "vertical"))
                                .viewport_from_layout(),
                        )
                    }),
            )
    }
}
