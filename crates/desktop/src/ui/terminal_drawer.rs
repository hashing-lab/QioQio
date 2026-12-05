use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::infra::terminal::TerminalColor;
use crate::state::AppState;
use crate::theme::T3Palette;

/// Minimalist Mac T3 Code `ThreadTerminalDrawer` (Images 5, 6, 7):
/// clean top hairline divider, floating compact top-right control pill
/// (`tabs | clear | + | close`), real `alacritty_terminal` ANSI grid, and minimal prompt.
pub fn render_terminal_drawer(
    app_state: &Entity<AppState>,
    terminal_input: &Entity<InputState>,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let radii = window_corner_radii(window, cx);
    let store = &app_state.read(cx).store;
    let sidebar_open = store.sidebar_open;
    let right_dock_open = store.right_dock_open;
    let active_idx = store.active_terminal_idx;
    let tab_titles: Vec<(usize, String)> = store
        .terminals
        .iter()
        .enumerate()
        .map(|(i, t)| (i, t.title.clone()))
        .collect();
    let lines = store
        .terminals
        .get(active_idx)
        .map(crate::infra::terminal::EmbeddedTerminal::snapshot_lines)
        .unwrap_or_default();

    let st_add = app_state.clone();
    let st_clear = app_state.clone();
    let st_close = app_state.clone();
    let st_run = app_state.clone();
    let inp_run = terminal_input.clone();

    v_flex()
        .relative()
        .size_full()
        .bg(palette.bg_terminal)
        .when(!sidebar_open, |this| this.rounded_bl(radii.bottom_left))
        .when(!right_dock_open, |this| this.rounded_br(radii.bottom_right))
        .border_t_1()
        .border_color(palette.border)
        // Clean flat 28px header bar (never overlaps line 0 of terminal output)
        .child(
            h_flex()
                .h(px(28.0))
                .px_3()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(palette.bg_titlebar)
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .overflow_hidden()
                        .children(tab_titles.into_iter().map(|(idx, title)| {
                            let is_active = idx == active_idx;
                            let st_sel = app_state.clone();
                            div()
                                .id(ElementId::Name(format!("term-tab-{idx}").into()))
                                .cursor_pointer()
                                .px_2()
                                .py(px(2.0))
                                .rounded_sm()
                                .text_size(px(11.0))
                                .bg(if is_active {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .text_color(if is_active {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    st_sel.update(cx, |s, cx| {
                                        s.store.active_terminal_idx = idx;
                                        cx.notify();
                                    });
                                })
                                .child(title)
                        })),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_0p5()
                        .flex_shrink_0()
                        .child(
                            Button::new("term-add-tab")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::Plus))
                                .tooltip("New Terminal Tab")
                                .on_click(move |_, _, cx| {
                                    st_add.update(cx, |s, cx| {
                                        s.store.add_terminal_tab();
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("term-clear")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::RefreshCw))
                                .tooltip("Clear Terminal")
                                .on_click(move |_, _, cx| {
                                    st_clear.update(cx, |s, cx| {
                                        s.store.run_terminal_command("clear");
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("term-drawer-hide")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::X))
                                .tooltip("Hide Terminal (Ctrl+J)")
                                .on_click(move |_, _, cx| {
                                    st_close.update(cx, |s, cx| {
                                        s.store.terminal_open = false;
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        // Alacritty Terminal Cell Grid Viewport
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_4()
                .pt_2p5()
                .pb_1()
                .gap_0p5()
                .overflow_y_scrollbar()
                .id("alacritty-grid-scroll")
                .children(lines.into_iter().map(|line| {
                    h_flex()
                        .min_h(px(16.0))
                        .text_size(px(12.0))
                        .children(line.spans.into_iter().map(|span| {
                            let fg = palette.terminal_fg(span.fg);
                            let mut el = div().text_color(fg).child(span.text);
                            if span.bg != TerminalColor::DefaultBg {
                                el = el.bg(palette.terminal_fg(span.bg));
                            }
                            if span.bold {
                                el = el.font_weight(gpui_kit::FontWeight::BOLD);
                            }
                            el
                        }))
                })),
        )
        // Minimal prompt input line
        .child(
            h_flex()
                .px_4()
                .py_1p5()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .text_color(palette.success)
                        .child("➜"),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(terminal_input).small().appearance(false)),
                )
                .child(
                    Button::new("term-run-btn")
                        .ghost()
                        .xsmall()
                        .label("↵")
                        .on_click(move |_, window, cx| {
                            let cmd = inp_run.read(cx).value().to_string();
                            inp_run.update(cx, |i, cx| i.set_value("", window, cx));
                            st_run.update(cx, |s, cx| {
                                s.run_terminal_command_live(cmd, cx);
                            });
                        }),
                ),
        )
}
