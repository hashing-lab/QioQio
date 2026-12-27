//! Width-aware composer controls and the single shared picker surface behind More.
use super::*;
use crate::ui::controls::{
    FLOATING_BUBBLE_PADDING, inline_label, style_floating_bubble, style_menu_row,
};
use crate::ui::popover::{ContentBuilder, OpenChangeHandler};
use gpui_kit::base::PopoverState;
use gpui_kit::base::actions::Cancel;
use gpui_kit::{AnyElement, Context, Pixels};

#[derive(Default)]
pub(super) struct ToolbarState {
    width: f32,
    open: bool,
    page: Option<(&'static str, Option<OpenChangeHandler>)>,
    cursor: usize,
    focus: Option<gpui_kit::FocusHandle>,
}

impl ToolbarState {
    fn back(&mut self, window: &mut Window, cx: &mut App) {
        if let Some((_, Some(callback))) = self.page.take() {
            callback(&false, window, cx);
        }
    }

    pub fn showing(&self, picker: &str) -> bool {
        self.page.as_ref().is_some_and(|(id, _)| *id == picker)
    }

    pub fn layout(&self, scale: f32, reserve: f32) -> Layout {
        // Freeze the current menu while it owns focus. A drag must not unmount a picker.
        let width = if self.width > 0.0 {
            self.width
        } else {
            CHAT_MAX_WIDTH
        };
        // Budget in the design baseline units so font zoom and running controls shrink
        // the space assigned to selectors. The final flex fallback handles longer translations.
        let available = width / scale - reserve;
        Layout {
            overflow: available < 535.0 || self.open,
            hide_context: available < 365.0 || self.showing("cmp-more-context"),
            label_width: px(((available - 174.0) * 0.48).clamp(86.0, 172.0) * scale),
        }
    }
}

pub(super) struct Layout {
    pub overflow: bool,
    pub hide_context: bool,
    pub label_width: Pixels,
}

pub(super) fn measure_toolbar(state: Entity<ToolbarState>) -> impl IntoElement {
    gpui_kit::canvas(
        move |bounds, window, cx| {
            let width = f32::from(bounds.size.width).round();
            if width > 0.0 && state.read(cx).width != width {
                state.update(cx, |s, cx| {
                    s.width = width;
                    cx.notify();
                });
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
    .top_0()
    .left_0()
}

struct Entry {
    id: &'static str,
    label: &'static str,
    value: String,
    content: ContentBuilder,
    change: Option<OpenChangeHandler>,
}

#[derive(Default)]
pub(super) struct MoreMenu(Vec<Entry>);

impl MoreMenu {
    pub fn push(
        &mut self,
        id: &'static str,
        label: &'static str,
        value: String,
        popover: FloatingPopover,
    ) {
        let (content, change) = popover.into_panel();
        self.0.push(Entry {
            id,
            label,
            value,
            content,
            change,
        });
    }

    pub fn render(
        self,
        state: Entity<ToolbarState>,
        locale: Locale,
        palette: DesktopPalette,
    ) -> Option<FloatingPopover> {
        if self.0.is_empty() {
            return None;
        }
        let label = tr(locale, "More controls", "更多操作");
        let trigger = icon_button(
            "cmp-more-btn",
            LucideIcon::Ellipsis,
            ControlSize::Compact,
            &palette,
        )
        .tab_stop(true)
        .accessibility_label(label)
        .tooltip(label);
        let on_toggle = state.clone();
        Some(
            FloatingPopover::new("cmp-more-popover")
                .placement(Placement::Top)
                .align(Align::End)
                .trigger(trigger)
                .on_open_change(move |open, window, cx| {
                    on_toggle.update(cx, |menu, cx| {
                        menu.open = *open;
                        if *open {
                            menu.cursor = 0;
                            menu.focus
                                .get_or_insert_with(|| cx.focus_handle())
                                .focus(window, cx);
                        } else {
                            menu.back(window, cx);
                        }
                        cx.notify();
                    });
                })
                .content(move |pop, window, cx| self.render_body(state, pop, window, cx, palette)),
        )
    }

    fn render_body(
        self,
        state: Entity<ToolbarState>,
        pop: &mut PopoverState,
        window: &mut Window,
        cx: &mut Context<PopoverState>,
        palette: DesktopPalette,
    ) -> AnyElement {
        let focus = state
            .read(cx)
            .focus
            .clone()
            .unwrap_or_else(|| cx.focus_handle());
        let page = state.read(cx).page.as_ref().map(|(id, _)| *id);
        let mut entries = self.0;
        if let Some(index) = entries.iter().position(|entry| Some(entry.id) == page) {
            let entry = entries.swap_remove(index);
            let body = (entry.content)(pop, window, cx);
            return div()
                .id("cmp-more-detail")
                .track_focus(&focus)
                .on_action(move |_: &Cancel, window, cx| {
                    state.update(cx, |s, cx| {
                        s.back(window, cx);
                        if let Some(focus) = &s.focus {
                            focus.focus(window, cx);
                        }
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .child(body)
                .test_support()
                .into_any_element();
        }

        if page.is_some() {
            // A live control can move back into the toolbar while its page is open
            // (e.g. the microphone starts recording or a model download begins).
            let parent = cx.entity();
            window.defer(cx, move |window, cx| {
                parent.update(cx, |panel, cx| panel.dismiss(window, cx));
            });
            return div().into_any_element();
        }

        let total = entries.len();
        let cursor = state.read(cx).cursor.min(total - 1);
        let menu = state.clone();
        let actions: Vec<_> = entries
            .iter()
            .map(|entry| (entry.id, entry.change.clone()))
            .collect();
        let pick = std::rc::Rc::new(move |index: usize, window: &mut Window, cx: &mut App| {
            let (id, change) = actions[index].clone();
            if let Some(handler) = &change {
                handler(&true, window, cx);
            }
            menu.update(cx, |s, cx| {
                s.page = Some((id, change));
                s.cursor = index;
                cx.notify();
            });
        });
        let mouse_pick = pick.clone();
        let rows = entries.into_iter().enumerate().map(move |(index, entry)| {
            let activate = mouse_pick.clone();
            h_flex()
                .id(entry.id)
                .role(gpui_kit::Role::Button)
                .aria_label(entry.label)
                .cursor_pointer()
                .w_full()
                .min_h(palette.controls.default_h)
                .px_2()
                .gap_2()
                .items_center()
                .map(style_menu_row)
                .when(index == cursor, |row| row.bg(palette.bg_row_active))
                .hover(move |s| s.bg(palette.action_hover()))
                .active(move |s| s.bg(palette.bg_row_active))
                .on_click(move |_, window, cx| activate(index, window, cx))
                .child(
                    inline_label(entry.label, palette.fonts.xs, &palette)
                        .text_color(palette.text_primary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_secondary)
                        .child(entry.value),
                )
                .child(
                    Icon::new(LucideIcon::ChevronRight)
                        .size(palette.controls.icon_sm)
                        .text_color(palette.text_muted),
                )
                .test_support()
        });
        style_floating_bubble(
            v_flex()
                .id("cmp-more-list")
                .track_focus(&focus)
                .w(px(258.0 * palette.ui_scale))
                .p(px(FLOATING_BUBBLE_PADDING))
                .gap(px(2.0))
                .on_key_down(move |ev, window, cx| {
                    let next = match ev.keystroke.key.as_str() {
                        "down" | "tab" if !ev.keystroke.modifiers.shift => (cursor + 1) % total,
                        "up" | "tab" => (cursor + total - 1) % total,
                        "enter" | "space" | "right" => {
                            pick(cursor, window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        _ => return,
                    };
                    state.update(cx, |s, cx| {
                        s.cursor = next;
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .children(rows)
                .test_support(),
            &palette,
        )
        .into_any_element()
    }
}
