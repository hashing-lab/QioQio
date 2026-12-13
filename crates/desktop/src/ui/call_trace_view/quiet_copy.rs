use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::{
    App, ClipboardItem, ElementId, FocusHandle, IntoElement, RenderOnce, Styled as _, Window,
};

use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

const FEEDBACK_TIME: Duration = Duration::from_secs(2);

struct CopyFeedback {
    focus: FocusHandle,
    generation: u64,
    copied: bool,
}

#[derive(IntoElement)]
pub(super) struct QuietCopy {
    pub(super) id: &'static str,
    pub(super) state_id: ElementId,
    pub(super) value: String,
    pub(super) locale: Locale,
    pub(super) palette: DesktopPalette,
}

impl RenderOnce for QuietCopy {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let feedback = window.use_keyed_state(self.state_id, cx, |_, cx| CopyFeedback {
            focus: cx.focus_handle(),
            generation: 0,
            copied: false,
        });
        let copied = feedback.read(cx).copied;
        let focus = feedback.read(cx).focus.clone();
        let value = self.value;
        action_button(
            self.id,
            tr(self.locale, "Copy", "复制"),
            ControlTone::Ghost,
            ControlSize::Compact,
            &self.palette,
        )
        .track_focus(&focus)
        .icon(
            Icon::new(if copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .size(self.palette.icon(11.5)),
        )
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if !focus.is_focused(window) {
                focus.focus(window, cx);
            }
            // Feedback must not disable the action: another control may have copied
            // a different value in the intervening time.
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            let generation = feedback.update(cx, |state, _| {
                state.generation = state.generation.wrapping_add(1);
                state.copied = true;
                state.generation
            });
            window.refresh();
            let weak = feedback.downgrade();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(FEEDBACK_TIME).await;
                let _ = weak.update(cx, |state, cx| {
                    if state.generation == generation {
                        state.copied = false;
                        cx.refresh_windows();
                    }
                });
            })
            .detach();
        })
    }
}
