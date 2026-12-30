use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};

use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

const FEEDBACK_DURATION: Duration = Duration::from_millis(1_800);

struct CopyFeedbackState {
    focus: FocusHandle,
    generation: u64,
    copied: bool,
}

fn trigger_copy(
    feedback: &gpui_kit::Entity<CopyFeedbackState>,
    focus: Option<&FocusHandle>,
    value: &str,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(focus) = focus
        && !focus.is_focused(window)
    {
        focus.focus(window, cx);
    }
    // Never disable repeat copy while the checkmark is showing: the clipboard may have
    // changed externally in the meantime.
    cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
    let generation = feedback.update(cx, |state, _| {
        state.generation = state.generation.wrapping_add(1);
        state.copied = true;
        state.generation
    });
    window.refresh();
    let weak = feedback.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FEEDBACK_DURATION).await;
        let _ = weak.update(cx, |state, cx| {
            if state.generation == generation {
                state.copied = false;
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

/// Quiet icon-only copy control that swaps `Copy` -> `Check` in place for 1.8s
/// instead of emitting a floating toast popup.
#[derive(IntoElement)]
pub struct QuietCopyIcon {
    id: ElementId,
    state_id: ElementId,
    value: String,
    label: SharedString,
    palette: DesktopPalette,
    side: Pixels,
    icon_size: Pixels,
    icon_color: Hsla,
    hover_bg: Hsla,
    hover_group: Option<SharedString>,
}

impl QuietCopyIcon {
    #[must_use]
    pub fn new(
        id: impl Into<SharedString>,
        value: String,
        label: impl Into<SharedString>,
        palette: &DesktopPalette,
    ) -> Self {
        let id_str: SharedString = id.into();
        let state_id = ElementId::Name(format!("quiet-copy-icon/{id_str}").into());
        Self {
            id: ElementId::Name(id_str),
            state_id,
            value,
            label: label.into(),
            palette: *palette,
            side: palette.controls.compact_h,
            icon_size: palette.controls.icon_sm,
            icon_color: palette.text_muted,
            hover_bg: palette.bg_row_hover,
            hover_group: None,
        }
    }

    #[must_use]
    pub fn with_scope(mut self, scope: impl std::fmt::Display) -> Self {
        let id_dbg = format!("quiet-copy-icon/{scope}/{:?}", self.id);
        self.state_id = ElementId::Name(id_dbg.into());
        self
    }

    #[must_use]
    pub fn side(mut self, side: Pixels) -> Self {
        self.side = side;
        self
    }

    #[must_use]
    pub fn icon_size(mut self, size: Pixels) -> Self {
        self.icon_size = size;
        self
    }

    #[must_use]
    pub fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = color;
        self
    }

    #[must_use]
    pub fn hover_bg(mut self, bg: Hsla) -> Self {
        self.hover_bg = bg;
        self
    }

    /// Hide until the enclosing `group` is hovered (or focused, or showing the post-copy check).
    #[must_use]
    pub fn reveal_on_group(mut self, group: SharedString) -> Self {
        self.hover_group = Some(group);
        self
    }
}

impl RenderOnce for QuietCopyIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let feedback = window.use_keyed_state(self.state_id, cx, |_, cx| CopyFeedbackState {
            focus: cx.focus_handle().tab_stop(true),
            generation: 0,
            copied: false,
        });
        let copied = feedback.read(cx).copied;
        let label = self.label;
        let palette = self.palette;
        let hover_bg = self.hover_bg;
        let value_click = self.value.clone();
        let value_key = self.value;
        let fb_click = feedback.clone();
        let fb_key = feedback;

        div()
            .id(self.id)
            .flex()
            .flex_shrink_0()
            .cursor_pointer()
            .size(self.side)
            .items_center()
            .justify_center()
            .rounded(palette.controls.radius_sm)
            .when_some(self.hover_group, |el, group| {
                if copied {
                    el.opacity(1.0)
                } else {
                    el.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
                }
            })
            .role(gpui_kit::Role::Button)
            .aria_label(label.clone())
            .focusable()
            .tab_stop(true)
            .focus(|s| s.opacity(1.0))
            .focus_visible(move |s| s.opacity(1.0).bg(palette.bg_row_active))
            .hover(move |s| s.bg(hover_bg))
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                trigger_copy(&fb_click, None, &value_click, window, cx);
            })
            .on_key_down(move |event, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    trigger_copy(&fb_key, None, &value_key, window, cx);
                }
            })
            .child(
                Icon::new(if copied {
                    LucideIcon::Check
                } else {
                    LucideIcon::Copy
                })
                .size(self.icon_size)
                .text_color(if copied {
                    palette.success
                } else {
                    self.icon_color
                }),
            )
            .test_support()
    }
}

/// Quiet labeled copy button that swaps its icon to `Check` for 1.8s in place
/// without popping a floating toast.
#[derive(IntoElement)]
pub struct QuietCopyButton {
    id: SharedString,
    state_id: ElementId,
    label: SharedString,
    value: String,
    tone: ControlTone,
    size: ControlSize,
    palette: DesktopPalette,
    disabled: bool,
}

impl QuietCopyButton {
    #[must_use]
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: String,
        tone: ControlTone,
        size: ControlSize,
        palette: &DesktopPalette,
    ) -> Self {
        let id = id.into();
        let state_id = ElementId::Name(format!("quiet-copy-btn/{id}").into());
        Self {
            id,
            state_id,
            label: label.into(),
            value,
            tone,
            size,
            palette: *palette,
            disabled: false,
        }
    }

    #[must_use]
    pub fn with_scope(mut self, scope: impl std::fmt::Display) -> Self {
        self.state_id = ElementId::Name(format!("quiet-copy-btn/{scope}/{}", self.id).into());
        self
    }

    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for QuietCopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let feedback = window.use_keyed_state(self.state_id, cx, |_, cx| CopyFeedbackState {
            focus: cx.focus_handle().tab_stop(true),
            generation: 0,
            copied: false,
        });
        let copied = feedback.read(cx).copied;
        let focus = feedback.read(cx).focus.clone();
        let value = self.value;
        let icon_size = if self.size == ControlSize::Compact {
            self.palette.icon(11.5)
        } else {
            self.palette.controls.icon_sm
        };
        action_button(self.id, self.label, self.tone, self.size, &self.palette)
            .track_focus(&focus)
            .disabled(self.disabled)
            .icon(
                Icon::new(if copied {
                    LucideIcon::Check
                } else {
                    LucideIcon::Copy
                })
                .size(icon_size)
                .when(copied, |ic| ic.text_color(self.palette.success)),
            )
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                trigger_copy(&feedback, Some(&focus), &value, window, cx);
            })
    }
}
