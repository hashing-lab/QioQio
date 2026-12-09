use super::*;

use gpui_kit::RenderOnce;

/// A quiet native disclosure for technical data that isn't needed on the main path.
#[derive(IntoElement)]
pub(super) struct Details {
    id: ElementId,
    label: gpui_kit::SharedString,
    content: AnyElement,
    palette: DesktopPalette,
}

impl Details {
    pub(super) fn new(
        id: impl Into<ElementId>,
        label: impl Into<gpui_kit::SharedString>,
        content: impl IntoElement,
        palette: &DesktopPalette,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            content: content.into_any_element(),
            palette: *palette,
        }
    }
}

impl RenderOnce for Details {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state((self.id.clone(), "details"), cx, |_, _| false);
        let expanded = *state.read(cx);
        let triangle = if expanded {
            LucideIcon::ChevronDown
        } else {
            LucideIcon::ChevronRight
        };
        let palette = self.palette;
        v_flex()
            .min_w_0()
            .w_full()
            .items_start()
            .gap_1()
            .child(
                action_button(
                    self.id,
                    self.label,
                    ControlTone::Ghost,
                    ControlSize::Compact,
                    &palette,
                )
                .icon(Icon::new(triangle))
                .aria_expanded(expanded)
                .on_click(move |_, _, cx| {
                    state.update(cx, |is_open, cx| {
                        *is_open = !*is_open;
                        cx.notify();
                    });
                }),
            )
            .when(expanded, |el| el.child(self.content))
    }
}
