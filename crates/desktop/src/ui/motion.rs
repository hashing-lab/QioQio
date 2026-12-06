//! Composable GPUI animation and transition helpers for QioQio Desktop.
//!
//! Built directly on `gpui_kit::Animation`, `AnimationExt`, `ease_out_quint`, `ease_in_out`,
//! and `pulsating_between`. All entrance animations start above zero opacity (`>= 0.18`) and
//! never animate box dimensions from zero so layout bounds remain non-zero on frame 0 and
//! automatically honor `App::reduce_motion`.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, ElementId, IntoElement, ParentElement as _,
    Styled as _, div, ease_in_out, ease_out_quint, pulsating_between, px,
};

pub const DURATION_FAST_MS: u64 = 140;
pub const DURATION_NORMAL_MS: u64 = 200;
pub const DURATION_DRAWER_MS: u64 = 220;
pub const DURATION_PULSE_MS: u64 = 1500;

/// Smooth dim backdrop fade-in for centered modals (`160ms` quintic ease-out).
#[allow(dead_code)]
pub fn animate_modal_backdrop(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .absolute()
        .inset_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.2 + 0.8 * delta),
        )
}

/// Upward float-in transition for modal cards (`210ms` quintic ease-out).
pub fn animate_modal_card(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
        |this, delta| this.opacity(0.2 + 0.8 * delta).mt(px(10.0 * (1.0 - delta))),
    )
}

/// Crisp popover float entrance (`150ms` quintic ease-out).
#[allow(dead_code)]
pub fn animate_popover(el: impl IntoElement, anim_id: impl Into<ElementId>) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
        |this, delta| this.opacity(0.25 + 0.75 * delta).mt(px(6.0 * (1.0 - delta))),
    )
}

/// Right-edge engineering drawer slide-in (`220ms` quintic ease-out).
pub fn animate_drawer_right(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(DURATION_DRAWER_MS)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.3 + 0.7 * delta).ml(px(16.0 * (1.0 - delta))),
        )
}

/// Subtle primary surface / sub-page cross-slide entrance (`170ms` quintic ease-out).
pub fn animate_page_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(170)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.35 + 0.65 * delta).mt(px(5.0 * (1.0 - delta))),
        )
}

/// Subtle timeline message entrance (`190ms` quintic ease-out).
#[allow(dead_code)]
pub fn animate_message_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .w_full()
        .min_w_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.25 + 0.75 * delta).mt(px(8.0 * (1.0 - delta))),
        )
}

/// Bottom-right toast slide-in (`200ms` quintic ease-out).
pub fn animate_toast_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().w_full().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(DURATION_NORMAL_MS)).with_easing(ease_out_quint()),
        |this, delta| this.opacity(0.2 + 0.8 * delta).ml(px(18.0 * (1.0 - delta))),
    )
}

/// Smooth disclosure reveal for collapsible panels (`160ms` ease-in-out).
pub fn animate_expand_reveal(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .w_full()
        .min_w_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(160)).with_easing(ease_in_out),
            |this, delta| this.opacity(0.3 + 0.7 * delta).mt(px(-4.0 * (1.0 - delta))),
        )
}

/// Calm breathing pulse for active status indicators & streaming cursors (capped at 30 FPS).
pub fn animate_pulse(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
    min_opacity: f32,
    duration_ms: u64,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(duration_ms))
            .repeat()
            .with_easing(pulsating_between(min_opacity.clamp(0.15, 0.95), 1.0))
            .with_max_fps(30.0),
        gpui_kit::Styled::opacity,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_durations_are_responsive() {
        const {
            assert!(DURATION_FAST_MS < DURATION_NORMAL_MS);
            assert!(DURATION_NORMAL_MS <= DURATION_DRAWER_MS);
            assert!(DURATION_DRAWER_MS < 350);
            assert!(DURATION_PULSE_MS >= 800);
        }
    }
}
