use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::base::actions::Confirm;
use gpui_kit::base::{Align, POPUP_PRIORITY, Placement, PopoverState, Positioner, Selectable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Bounds, Context, ElementId, Entity, FocusHandle, Focusable as _, Global,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, RenderOnce,
    Role, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, canvas, deferred, div,
    px,
};

const POPOVER_CONTEXT: &str = "Popover";
const CONTENT_CONTEXT: &str = "PopoverContent";
const WINDOW_MARGIN: Pixels = px(8.0);

/// Global registry tracking open [`FloatingPopover`] instances via [`WeakEntity`] handles so
/// native child views (e.g. macOS `WKWebView`) can detect floating popover occlusion without
/// ever leaking stale entries when popovers unmount while open (`Esc`, thread switch, etc.).
#[derive(Default)]
pub struct FloatingPopoverRegistry {
    entries: RefCell<HashMap<ElementId, WeakEntity<PopoverState>>>,
}

impl Global for FloatingPopoverRegistry {}

impl FloatingPopoverRegistry {
    fn prune_entries(entries: &mut HashMap<ElementId, WeakEntity<PopoverState>>, cx: &App) {
        entries.retain(|_, weak| weak.upgrade().is_some_and(|entity| entity.read(cx).is_open()));
    }

    pub fn register(id: ElementId, state: &Entity<PopoverState>, cx: &mut App) -> bool {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self::default());
        }
        let weak = state.downgrade();
        let Some(registry) = cx.try_global::<Self>() else {
            return false;
        };
        let mut entries = registry.entries.borrow_mut();
        let had_open = !entries.is_empty();
        Self::prune_entries(&mut entries, cx);
        let inserted_new = entries.insert(id, weak).is_none();
        let has_open = !entries.is_empty();
        inserted_new || had_open != has_open
    }

    pub fn unregister(id: &ElementId, cx: &App) -> bool {
        let Some(registry) = cx.try_global::<Self>() else {
            return false;
        };
        let mut entries = registry.entries.borrow_mut();
        let had_open = !entries.is_empty();
        let removed = entries.remove(id).is_some();
        Self::prune_entries(&mut entries, cx);
        let has_open = !entries.is_empty();
        removed || had_open != has_open
    }
}

/// Returns `true` if any live [`FloatingPopover`] is currently open, pruning dropped or closed
/// popover handles before checking.
#[must_use]
pub fn has_open_floating_popover(cx: &App) -> bool {
    let Some(registry) = cx.try_global::<FloatingPopoverRegistry>() else {
        return false;
    };
    let mut entries = registry.entries.borrow_mut();
    FloatingPopoverRegistry::prune_entries(&mut entries, cx);
    !entries.is_empty()
}

#[derive(Default)]
struct TriggerBoundsState {
    bounds: Bounds<Pixels>,
    captured: bool,
}

type TriggerBuilder = Box<dyn FnOnce(bool, &Window, &App) -> AnyElement>;
pub(super) type ContentBuilder =
    Box<dyn FnOnce(&mut PopoverState, &mut Window, &mut Context<PopoverState>) -> AnyElement>;
pub(super) type OpenChangeHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// Auto-flipping floating popover backed by `gpui_kit::base::Positioner::side`.
///
/// Unlike `gpui_kit::component::popover::Popover::anchor(Anchor)` — which names the popover's
/// *own* corner (`BottomLeft` opens *above* the trigger) and clamps without flipping —
/// `FloatingPopover` declares the explicit side relative to the trigger:
/// - `Placement::Bottom` opens **below** the trigger and flips to **above** when viewport room
///   below is insufficient (ideal for sidebar filters, row action menus, and scrollable Settings).
/// - `Placement::Top` opens **above** the trigger and flips to **below** when headroom above is
///   insufficient (ideal for bottom-docked Composer and Status Bar menus).
#[derive(IntoElement)]
pub struct FloatingPopover {
    id: ElementId,
    placement: Placement,
    align: Align,
    offset: Pixels,
    full_width: bool,
    default_open: bool,
    open: Option<bool>,
    tracked_focus_handle: Option<FocusHandle>,
    trigger: Option<TriggerBuilder>,
    content: Option<ContentBuilder>,
    mouse_button: MouseButton,
    overlay_closable: bool,
    on_open_change: Option<OpenChangeHandler>,
}

impl FloatingPopover {
    #[must_use]
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            placement: Placement::Bottom,
            align: Align::Start,
            offset: px(6.0),
            full_width: false,
            default_open: false,
            open: None,
            tracked_focus_handle: None,
            trigger: None,
            content: None,
            mouse_button: MouseButton::Left,
            overlay_closable: true,
            on_open_change: None,
        }
    }

    /// Reuse the picker in a shared popover, with a single focus and dismissal scope.
    pub(super) fn into_panel(self) -> (ContentBuilder, Option<OpenChangeHandler>) {
        (self.content.expect("embedded picker must have content"), self.on_open_change)
    }

    /// Preferred side of the trigger to open on; automatically flips to the opposite side if it
    /// does not fit within the viewport.
    #[must_use]
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Alignment along the chosen side (`Align::Start` = left-aligned, `Align::End` = right-aligned).
    #[must_use]
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Gap in pixels between the trigger edge and the popover surface (default `6px`).
    #[must_use]
    pub fn offset(mut self, offset: Pixels) -> Self {
        self.offset = offset;
        self
    }

    /// Stretch the popover wrapper to fill its parent width (`w_full`), so full-width sidebar rows
    /// anchor side popovers flush with the row's outer edge.
    #[must_use]
    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// Controlled open state (pair with [`Self::on_open_change`]).
    #[must_use]
    pub fn open(mut self, open: bool) -> Self {
        self.open = Some(open);
        self
    }

    /// Callback invoked whenever user interaction opens or dismisses the popover.
    #[must_use]
    pub fn on_open_change<F>(mut self, callback: F) -> Self
    where
        F: Fn(&bool, &mut Window, &mut App) + 'static,
    {
        self.on_open_change = Some(Rc::new(callback));
        self
    }

    /// Interactive trigger element whose measured bounds anchor the popover.
    #[must_use]
    pub fn trigger<T>(mut self, trigger: T) -> Self
    where
        T: Selectable + IntoElement + 'static,
    {
        self.trigger = Some(Box::new(|is_open, _, _| {
            let already_open = trigger.is_open();
            trigger.open(already_open || is_open).into_any_element()
        }));
        self
    }

    /// Builder for the floating surface rendered when the popover is open.
    #[must_use]
    pub fn content<F, E>(mut self, content: F) -> Self
    where
        E: IntoElement,
        F: FnOnce(&mut PopoverState, &mut Window, &mut Context<PopoverState>) -> E + 'static,
    {
        self.content = Some(Box::new(move |state, window, cx| {
            content(state, window, cx).into_any_element()
        }));
        self
    }
}

impl RenderOnce for FloatingPopover {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, cx| {
            PopoverState::new(self.default_open, cx)
        });
        state.update(cx, |state, cx| {
            state.track_focus(self.tracked_focus_handle);
            state.set_on_open_change(self.on_open_change);
            if let Some(open) = self.open {
                state.sync_open(open, window, cx);
            }
        });

        let open = state.read(cx).is_open();
        let focus_handle = state.read(cx).focus_handle(cx);
        let Some(trigger) = self.trigger else {
            if FloatingPopoverRegistry::unregister(&self.id, cx) {
                window.request_animation_frame();
            }
            return div().id("empty-floating-popover").into_any_element();
        };
        let registry_changed = if open {
            FloatingPopoverRegistry::register(self.id.clone(), &state, cx)
        } else {
            FloatingPopoverRegistry::unregister(&self.id, cx)
        };
        if registry_changed {
            window.request_animation_frame();
        }

        let bounds_state = window.use_keyed_state((self.id.clone(), "trigger-bounds"), cx, |_, _| {
            TriggerBoundsState::default()
        });
        let parent_view_id = window.current_view();

        let root = div()
            .id(self.id.clone())
            .when(self.full_width, gpui_kit::Styled::w_full)
            .child(trigger(open, window, cx))
            .child(
                canvas(
                    {
                        let bounds_state = bounds_state.clone();
                        move |bounds, window, cx| {
                            let changed = bounds_state.update(cx, |st, _| {
                                let changed = !st.captured || st.bounds != bounds;
                                st.bounds = bounds;
                                st.captured = true;
                                changed
                            });
                            if changed && open {
                                window.request_animation_frame();
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
                .top_0()
                .left_0(),
            )
            .key_context(POPOVER_CONTEXT)
            .on_action({
                let state = state.clone();
                move |_: &Confirm, window, cx| {
                    state.update(cx, |state, cx| state.toggle_open(window, cx));
                    cx.notify(parent_view_id);
                }
            })
            .on_mouse_down(self.mouse_button, {
                let state = state.clone();
                move |_, window, cx| {
                    cx.stop_propagation();
                    state.update(cx, |state, cx| {
                        if state.is_open() == open {
                            state.toggle_open(window, cx);
                        }
                    });
                    cx.notify(parent_view_id);
                }
            });

        if !open {
            return root.into_any_element();
        }
        let (captured, trigger_bounds) = {
            let st = bounds_state.read(cx);
            (st.captured, st.bounds)
        };
        if !captured {
            return root.into_any_element();
        }

        let content = div()
            .id("content")
            .role(Role::Dialog)
            .occlude()
            .tab_group()
            .track_focus(&focus_handle)
            .key_context(CONTENT_CONTEXT)
            .on_action(window.listener_for(&state, PopoverState::on_action_cancel))
            .when_some(self.content, |this, content| {
                this.child(state.update(cx, |state, cx| (content)(state, window, cx)))
            })
            .when(self.overlay_closable, |this| {
                this.on_mouse_down_out({
                    let state = state.clone();
                    move |_, window, cx| {
                        state.update(cx, |state, cx| state.dismiss(window, cx));
                        cx.notify(parent_view_id);
                    }
                })
            });

        root.child(
            deferred(
                Positioner::side(trigger_bounds)
                    .placement(self.placement)
                    .align(self.align)
                    .offset(self.offset)
                    .margin(WINDOW_MARGIN)
                    .occlude()
                    .child(content),
            )
            .with_priority(POPUP_PRIORITY),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;

    use super::*;

    #[gpui_kit::test]
    fn registry_reports_state_transitions_only_when_open_status_changes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let id = ElementId::Name("test-popover".into());
        assert!(!cx.read(|cx| FloatingPopoverRegistry::unregister(&id, cx)));

        let win = cx.add_window(|_, _| gpui_kit::Empty);
        let state = win
            .update(cx, |_, _, cx| cx.new(|cx| PopoverState::new(true, cx)))
            .expect("popover state");

        assert!(cx.update(|cx| FloatingPopoverRegistry::register(id.clone(), &state, cx)));
        assert!(!cx.update(|cx| FloatingPopoverRegistry::register(id.clone(), &state, cx)));
        assert!(cx.read(has_open_floating_popover));

        assert!(cx.read(|cx| FloatingPopoverRegistry::unregister(&id, cx)));
        assert!(!cx.read(|cx| FloatingPopoverRegistry::unregister(&id, cx)));
        assert!(!cx.read(has_open_floating_popover));
    }
}
