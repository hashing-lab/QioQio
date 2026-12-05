use gpui_kit::component::{GlobalState, InteractiveElementExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Decorations, ElementId, InteractiveElement as _, IntoElement,
    MouseButton, MouseMoveEvent, ParentElement, Render, RenderOnce, StyleRefinement, Styled,
    Window, WindowControlArea, div,
};

struct WindowDragState {
    should_move: bool,
}

impl Render for WindowDragState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Draggable top-chrome container matching `gpui-kit::component::TitleBar` drag semantics:
/// - Left-drag on non-interactive space starts an OS window move (`start_window_move`),
/// - Controls that call `window.prevent_default()` on mouse-down keep their click cleanly,
/// - Double-click zooms on Linux or runs `titlebar_double_click()` on macOS,
/// - Right-click on Linux client-side decorated windows opens the compositor window menu.
#[derive(IntoElement)]
pub struct WindowDragHeader {
    id: ElementId,
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl WindowDragHeader {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            children: Vec::new(),
        }
    }
}

impl Styled for WindowDragHeader {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for WindowDragHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for WindowDragHeader {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_linux = cfg!(target_os = "linux");
        let is_macos = cfg!(target_os = "macos");
        let is_client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });

        let state = window.use_state(cx, |_window, _cx| WindowDragState {
            should_move: false,
        });

        let mut root = div().id(self.id).window_control_area(WindowControlArea::Drag);
        *root.style() = self.style;

        root.on_double_click(move |_, window, _| {
            if is_macos {
                window.titlebar_double_click();
            } else {
                window.zoom_window();
            }
        })
        .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
            state.should_move = false;
        }))
        .on_mouse_down(
            MouseButton::Left,
            window.listener_for(&state, |state, _, window, cx| {
                state.should_move = !window.default_prevented();
                GlobalState::suppress_text_selection(cx);
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            window.listener_for(&state, |state, _, _, _| {
                state.should_move = false;
            }),
        )
        .on_mouse_move(window.listener_for(
            &state,
            |state, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    state.should_move = false;
                    return;
                }
                if state.should_move {
                    state.should_move = false;
                    cx.stop_active_drag(window);
                    window.start_window_move();
                }
            },
        ))
        .when(is_linux && is_client_decorated, |this| {
            this.on_mouse_down(MouseButton::Right, |ev, window, _| {
                if !window.default_prevented() {
                    window.show_window_menu(ev.position);
                }
            })
        })
        .children(self.children)
    }
}

/// Returns whether the desktop shell should render a single full-width top `TitleBar`
/// above the Rail and Sidebar. Enabled by default on macOS so native traffic lights
/// never collide with the 48px Icon Rail or Sidebar header; can also be previewed on
/// Linux with `QIOQIO_DESKTOP_UNIFIED_TITLEBAR=1`.
#[must_use]
pub fn use_unified_top_titlebar() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    std::env::var("QIOQIO_DESKTOP_UNIFIED_TITLEBAR")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}
