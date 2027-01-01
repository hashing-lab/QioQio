use crate::ui::panel_tabs::{close_button, panel_tab, tab_edge_fades};
use gpui_kit::base::{InteractiveElementExt as _, Tabs};
use gpui_kit::component::scroll::ScrollableMask;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Bounds, ClipboardItem, CursorStyle, ElementId, Entity, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ScrollEvent, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::i18n::tr;
use crate::infra::terminal::{
    PtyStatus, TerminalGridPos, TerminalSelection, TerminalSpan, encode_keystroke_to_pty,
    evaluate_terminal_scroll_wheel, extract_selection_text, line_plain_text, word_bounds_at,
};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, status_label};

const MAX_SCROLLBACK_RENDER_LINES: usize = 500;
const TERM_PAD_LEFT: f32 = 14.0;
pub(super) const TERM_PAD_TOP: f32 = 4.0;

/// Minimalist native integrated terminal drawer backed by `alacritty_terminal` + persistent
/// OS `rightkit-pty` interactive shells (multi-line selection, context menu, copy/paste, sticky scroll).
#[allow(clippy::too_many_lines)]
pub fn render_terminal_drawer(
    app_state: &Entity<AppState>,
    terminal_focus: &FocusHandle,
    terminal_scroll: &ScrollHandle,
    tabs_scroll: &ScrollHandle,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let term_round_bl = !store.sidebar_open;
    let term_round_br = !store.right_dock_open;
    let locale = store.active_locale();
    let active_idx = store.active_terminal_idx;
    let active_term = store.terminals.get(active_idx);
    let pty_status = active_term
        .map(crate::infra::terminal::EmbeddedTerminal::pty_status)
        .unwrap_or(PtyStatus::Idle);
    let auto_scroll = store.terminal_auto_scroll;
    let selection = store.terminal_selection;
    let grid_focused = terminal_focus.is_focused(window);
    let tab_titles: Vec<(usize, String)> = store
        .terminals
        .iter()
        .enumerate()
        .map(|(i, t)| (i, t.title.clone()))
        .collect();
    let snapshot = active_term.map(|t| t.snapshot_viewport(MAX_SCROLLBACK_RENDER_LINES));
    let lines = snapshot.as_ref().map(|s| s.lines.clone()).unwrap_or_default();
    let cursor = snapshot.and_then(|s| s.cursor);
    let line_texts: Vec<String> = lines.iter().map(line_plain_text).collect();
    let line_lengths: Vec<usize> = line_texts.iter().map(|t| t.chars().count()).collect();
    let all_output_text = line_texts.join("\n");
    let selected_text = selection
        .filter(|s| !s.is_empty())
        .map(|s| extract_selection_text(&lines, s))
        .unwrap_or_default();
    let tab_count = store.terminals.len();

    let st_add = app_state.clone();
    let st_status_restart = app_state.clone();
    let st_close = app_state.clone();
    let st_term_ctx = app_state.clone();
    let st_key = app_state.clone();
    let st_paste_mid = app_state.clone();
    let st_mouse_down = app_state.clone();
    let st_mouse_move = app_state.clone();
    let st_mouse_up = app_state.clone();
    let st_wheel = app_state.clone();
    let st_jump = app_state.clone();
    let focus_click = terminal_focus.clone();
    let focus_key = terminal_focus.clone();
    let focus_ctx = terminal_focus.clone();
    let focus_status_restart = terminal_focus.clone();
    let scroll_down = terminal_scroll.clone();
    let scroll_move = terminal_scroll.clone();
    let scroll_wheel = terminal_scroll.clone();

    let add_tip = tr(locale, "New terminal", "新建终端");
    let hide_tip = tr(locale, "Hide terminal", "隐藏终端");

    let mono_font_px = palette.fs(12.0);
    let row_min_h = px((f32::from(mono_font_px) * 1.42).round().max(15.0));
    let row_h_px = f32::from(row_min_h);

    let mut probe_ts = window.text_style();
    probe_ts.font_family = palette.mono_font_family.into();
    probe_ts.font_size = mono_font_px.into();
    let probe_label: SharedString = "M".into();
    let shaped_probe = window.text_system().shape_line(
        probe_label.clone(),
        mono_font_px,
        &[probe_ts.to_run(probe_label.len())],
        None,
    );
    let cell_w = f32::from(shaped_probe.width).max(f32::from(mono_font_px) * 0.55);

    let sel_bg = palette.accent.opacity(if palette.is_dark { 0.34 } else { 0.18 });

    let line_texts_down = line_texts.clone();
    let line_texts_move = line_texts;
    let line_lengths_down = line_lengths.clone();
    let selected_key = selected_text.clone();
    let all_output_ctx = all_output_text;
    let selected_ctx = selected_text;
    let has_selection = !selected_ctx.is_empty();
    let last_line_row = line_lengths.len().saturating_sub(1);
    let last_line_col = line_lengths.last().copied().unwrap_or(0);

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .relative()
            .size_full()
            .bg(palette.bg_terminal)
            .border_t_1()
            .border_color(palette.border),
        term_round_bl,
        term_round_br,
        window,
        cx,
    )
        // The tab strip scrolls independently of the terminal grid and fixed actions.
        .child(
            h_flex()
                .h(palette.controls.default_h + px(8.))
                .flex_shrink_0()
                .px_3()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(palette.bg_sidebar)
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    Tabs::new("term-tab-strip")
                        .relative()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            h_flex()
                            .id("term-tabs-scroll")
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .overflow_x_scroll()
                            .lock_scroll_axis()
                            .track_scroll(tabs_scroll)
                            .children(tab_titles.into_iter().map(|(idx, title)| {
                                let is_active = idx == active_idx;
                                let st_tip = app_state.clone();
                                let st_sel = app_state.clone();
                                let st_mid_close = app_state.clone();
                                let st_btn_close = app_state.clone();
                                let st_tab_ctx = app_state.clone();
                                let focus_tab = terminal_focus.clone();
                                let close_label = format!("{} {title}", tr(locale, "Close", "关闭"));
                                panel_tab(ElementId::Name(format!("term-tab-{idx}").into()), is_active, palette, cx)
                                    .accessibility_label(title.clone())
                                    .set_position(idx + 1, tab_count)
                                    .max_w(px(168.))
                                    .tooltip(move |window, cx| {
                                        let store = &st_tip.read(cx).store;
                                        let Some(terminal) = store.terminals.get(idx) else {
                                            return Tooltip::new(tr(locale, "Terminal", "终端")).build(window, cx);
                                        };
                                        let (label, path) = if let Some(ref host) = terminal.remote_host {
                                            (
                                                tr(locale, "Remote SSH", "远程 SSH"),
                                                format!("{host}:{}", terminal.cwd),
                                            )
                                        } else {
                                            match terminal.live_shell_cwd() {
                                                Some(path) => (
                                                    tr(locale, "Shell directory", "终端目录"),
                                                    path.to_string_lossy().into_owned(),
                                                ),
                                                None => (
                                                    tr(locale, "Start directory", "启动目录"),
                                                    terminal.cwd.clone(),
                                                ),
                                            }
                                        };
                                        let path = path.replace(char::is_control, "�");
                                        Tooltip::new(format!("{label}: {path}")).build(window, cx)
                                    })
                                    .on_click(move |_, window, cx| {
                                        st_sel.update(cx, |s, cx| {
                                            s.store.active_terminal_idx = idx;
                                            s.store.terminal_selection = None;
                                            s.store.terminal_auto_scroll = true;
                                            s.store.terminal_output_seq =
                                                s.store.terminal_output_seq.wrapping_add(1);
                                            s.ensure_active_terminal_pty(cx);
                                            cx.notify();
                                        });
                                        window.focus(&focus_tab, cx);
                                    })
                                    .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                                        st_mid_close.update(cx, |s, cx| {
                                            s.close_terminal_tab_live(idx, cx);
                                        });
                                    })
                                    .child(Icon::new(LucideIcon::Terminal).size(palette.controls.icon_sm).flex_shrink_0())
                                    .child(div().min_w_0().truncate().child(title))
                                    .child(close_button(
                                        ElementId::Name(format!("term-tab-close-{idx}").into()),
                                        close_label, palette, cx,
                                    ).on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        st_btn_close.update(cx, |s, cx| {
                                            s.close_terminal_tab_live(idx, cx);
                                        });
                                    }))
                                    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        cx.stop_propagation();
                                        let st_new = st_tab_ctx.clone();
                                        let st_rst = st_tab_ctx.clone();
                                        let st_clr = st_tab_ctx.clone();
                                        let st_cls = st_tab_ctx.clone();
                                        let menu = ContextMenuBuilder::new(format!("term-tab-{idx}"))
                                            .item(
                                                "term-tab-new",
                                                tr(locale, "New tab", "新建标签"),
                                                Some(LucideIcon::Plus),
                                                move |_, cx| {
                                                    st_new.update(cx, |s, cx| {
                                                        s.add_terminal_tab_live(cx);
                                                    });
                                                },
                                            )
                                            .item(
                                                "term-tab-clear",
                                                tr(locale, "Clear", "清空"),
                                                Some(LucideIcon::RefreshCw),
                                                move |_, cx| {
                                                    st_clr.update(cx, |s, cx| {
                                                        s.store.active_terminal_idx = idx;
                                                        s.clear_active_terminal(cx);
                                                    });
                                                },
                                            )
                                            .item(
                                                "term-tab-restart",
                                                tr(locale, "Restart", "重启"),
                                                Some(LucideIcon::RotateCcw),
                                                move |_, cx| {
                                                    st_rst.update(cx, |s, cx| {
                                                        s.store.active_terminal_idx = idx;
                                                        s.restart_active_terminal_pty(cx);
                                                    });
                                                },
                                            )
                                            .separator()
                                            .item_full(
                                                "term-tab-close",
                                                tr(locale, "Close", "关闭"),
                                                Some(LucideIcon::X),
                                                None,
                                                ContextMenuTone::Danger,
                                                false,
                                                false,
                                                move |_, cx| {
                                                    st_cls.update(cx, |s, cx| {
                                                        s.close_terminal_tab_live(idx, cx);
                                                    });
                                                },
                                            );
                                        open_context_menu(&st_tab_ctx, ev.position, menu, window, cx);
                                    })
                            })))
                        .child(tab_edge_fades(tabs_scroll, palette.bg_sidebar))
                        .child(ScrollableMask::vertical_wheel(tabs_scroll)),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            icon_button(
                                "term-add-tab",
                                LucideIcon::Plus,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(add_tip)
                            .tooltip(add_tip)
                            .on_click(move |_, _, cx| {
                                st_add.update(cx, |s, cx| {
                                    s.add_terminal_tab_live(cx);
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "term-drawer-hide",
                                LucideIcon::ChevronDown,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(hide_tip)
                            .tooltip(hide_tip)
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.terminal_open = false;
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Compact status strip when the active shell has exited or failed to spawn
        .when(
            matches!(pty_status, PtyStatus::Exited { .. } | PtyStatus::Failed { .. }),
            |drawer| {
                let (is_failed, msg) = match &pty_status {
                    PtyStatus::Exited { shell, code } => (
                        false,
                        match (locale, code) {
                            (crate::i18n::Locale::EnUs, Some(c)) => {
                                format!("{shell} exited (code {c})")
                            }
                            (crate::i18n::Locale::EnUs, None) => format!("{shell} exited"),
                            (crate::i18n::Locale::ZhCn, Some(c)) => {
                                format!("{shell} 已退出（退出码 {c}）")
                            }
                            (crate::i18n::Locale::ZhCn, None) => format!("{shell} 已退出"),
                        },
                    ),
                    PtyStatus::Failed { shell, error } => (
                        true,
                        match locale {
                            crate::i18n::Locale::EnUs => format!("Failed to start {shell}: {error}"),
                            crate::i18n::Locale::ZhCn => format!("启动 {shell} 失败：{error}"),
                        },
                    ),
                    _ => unreachable!(),
                };
                let fg = if is_failed {
                    palette.danger
                } else {
                    palette.warning
                };
                let bg = if is_failed {
                    palette.danger_soft
                } else {
                    palette.warning_soft
                };
                drawer.child(
                    h_flex()
                        .id("term-pty-status-bar")
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(bg)
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(status_label(msg, fg, fg, palette).flex_1())
                        .child(
                            action_button(
                                "term-status-restart",
                                tr(locale, "Restart shell", "重启终端"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::RotateCcw).size(palette.controls.icon_sm))
                            .on_click(move |_, window, cx| {
                                st_status_restart.update(cx, |s, cx| {
                                    s.restart_active_terminal_pty(cx);
                                });
                                window.focus(&focus_status_restart, cx);
                            }),
                        )
                        .test_support(),
                )
            },
        )
        // Real Interactive Alacritty VT100 Grid Viewport (selection, context menu, sticky scroll)
        .child(
            v_flex()
                .id("alacritty-grid-viewport")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_flex()
                        .id("alacritty-grid-wrap")
                        .track_focus(terminal_focus)
                        .cursor(CursorStyle::IBeam)
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                            window.focus(&focus_click, cx);
                            let pos = point_to_grid_pos(
                                ev.position,
                                scroll_down.bounds(),
                                scroll_down.offset(),
                                cell_w,
                                row_h_px,
                                &line_texts_down,
                                ev.click_count >= 2,
                            );
                            st_mouse_down.update(cx, |s, cx| {
                                let next_sel = if ev.click_count >= 3 {
                                    let len = line_lengths_down.get(pos.row).copied().unwrap_or(0);
                                    TerminalSelection {
                                        anchor: TerminalGridPos { row: pos.row, col: 0 },
                                        focus: TerminalGridPos { row: pos.row, col: len },
                                        dragging: false,
                                    }
                                } else if ev.click_count == 2 {
                                    let line_txt = line_texts_down
                                        .get(pos.row)
                                        .map(String::as_str)
                                        .unwrap_or("");
                                    let (start, end) = word_bounds_at(line_txt, pos.col);
                                    TerminalSelection {
                                        anchor: TerminalGridPos {
                                            row: pos.row,
                                            col: start,
                                        },
                                        focus: TerminalGridPos {
                                            row: pos.row,
                                            col: end,
                                        },
                                        dragging: false,
                                    }
                                } else if ev.modifiers.shift {
                                    let anchor = s
                                        .store
                                        .terminal_selection
                                        .map(|prev| prev.anchor)
                                        .unwrap_or(pos);
                                    TerminalSelection {
                                        anchor,
                                        focus: pos,
                                        dragging: true,
                                    }
                                } else {
                                    TerminalSelection {
                                        anchor: pos,
                                        focus: pos,
                                        dragging: true,
                                    }
                                };
                                s.store.terminal_selection = Some(next_sel);
                                cx.notify();
                            });
                        })
                        .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                return;
                            }
                            let pos = point_to_grid_pos(
                                ev.position,
                                scroll_move.bounds(),
                                scroll_move.offset(),
                                cell_w,
                                row_h_px,
                                &line_texts_move,
                                false,
                            );
                            st_mouse_move.update(cx, |s, cx| {
                                if let Some(sel) = s.store.terminal_selection.as_mut()
                                    && sel.dragging
                                    && sel.focus != pos
                                {
                                    sel.focus = pos;
                                    cx.notify();
                                }
                            });
                        })
                        .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                            st_mouse_up.update(cx, |s, cx| {
                                if let Some(mut sel) = s.store.terminal_selection
                                    && sel.dragging
                                {
                                    sel.dragging = false;
                                    s.store.terminal_selection =
                                        if sel.is_empty() { None } else { Some(sel) };
                                    cx.notify();
                                }
                            });
                        })
                        .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if !focus_key.is_focused(window) {
                                return;
                            }
                            // Allow toggle-terminal shortcut (Cmd+J on macOS, Ctrl+J on Linux/Windows) to bubble.
                            #[cfg(target_os = "macos")]
                            if ev.keystroke.modifiers.platform
                                && !ev.keystroke.modifiers.control
                                && ev.keystroke.key.eq_ignore_ascii_case("j")
                            {
                                return;
                            }
                            #[cfg(not(target_os = "macos"))]
                            if ev.keystroke.modifiers.control
                                && !ev.keystroke.modifiers.shift
                                && !ev.keystroke.modifiers.alt
                                && ev.keystroke.key.eq_ignore_ascii_case("j")
                            {
                                return;
                            }

                            // macOS Cmd shortcuts: support Cmd+V paste and Cmd+C copy, let other Cmd+* bubble.
                            if ev.keystroke.modifiers.platform {
                                if ev.keystroke.key.eq_ignore_ascii_case("v")
                                    && let Some(txt) =
                                        cx.read_from_clipboard().and_then(|c| c.text())
                                {
                                    st_key.update(cx, |s, cx| {
                                        s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                                    });
                                    cx.stop_propagation();
                                } else if ev.keystroke.key.eq_ignore_ascii_case("c")
                                    && !selected_key.is_empty()
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        selected_key.clone(),
                                    ));
                                    st_key.update(cx, |s, cx| {
                                        if s.store.terminal_selection.take().is_some() {
                                            cx.notify();
                                        }
                                    });
                                    cx.stop_propagation();
                                }
                                return;
                            }

                            // Linux / Windows Ctrl+Shift+V paste and Ctrl+Shift+C copy.
                            if ev.keystroke.modifiers.control && ev.keystroke.modifiers.shift {
                                if ev.keystroke.key.eq_ignore_ascii_case("v")
                                    && let Some(txt) =
                                        cx.read_from_clipboard().and_then(|c| c.text())
                                {
                                    st_key.update(cx, |s, cx| {
                                        s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                                    });
                                    cx.stop_propagation();
                                    return;
                                }
                                if ev.keystroke.key.eq_ignore_ascii_case("c") {
                                    if !selected_key.is_empty() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            selected_key.clone(),
                                        ));
                                        st_key.update(cx, |s, cx| {
                                            if s.store.terminal_selection.take().is_some() {
                                                cx.notify();
                                            }
                                        });
                                        cx.stop_propagation();
                                    }
                                    return;
                                }
                            }

                            // Plain Ctrl+C copies when a text selection is active; otherwise sends SIGINT.
                            if ev.keystroke.modifiers.control
                                && !ev.keystroke.modifiers.shift
                                && !ev.keystroke.modifiers.alt
                                && ev.keystroke.key.eq_ignore_ascii_case("c")
                                && !selected_key.is_empty()
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    selected_key.clone(),
                                ));
                                st_key.update(cx, |s, cx| {
                                    s.store.terminal_selection = None;
                                    cx.notify();
                                });
                                cx.stop_propagation();
                                return;
                            }

                            // Escape clears an active selection before forwarding \x1b to PTY.
                            if ev.keystroke.key == "escape"
                                && !ev.keystroke.modifiers.control
                                && !ev.keystroke.modifiers.alt
                                && !selected_key.is_empty()
                            {
                                st_key.update(cx, |s, cx| {
                                    s.store.terminal_selection = None;
                                    cx.notify();
                                });
                                cx.stop_propagation();
                                return;
                            }

                            if let Some(bytes) = encode_keystroke_to_pty(
                                &ev.keystroke.key,
                                ev.keystroke.key_char.as_deref(),
                                ev.keystroke.modifiers.control,
                                ev.keystroke.modifiers.alt,
                                ev.keystroke.modifiers.shift,
                            ) {
                                st_key.update(cx, |s, cx| {
                                    s.send_terminal_pty_bytes(&bytes, cx);
                                });
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                            let clip = cx
                                .read_from_primary()
                                .or_else(|| cx.read_from_clipboard())
                                .and_then(|c| c.text());
                            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                            let clip = cx.read_from_clipboard().and_then(|c| c.text());
                            if let Some(txt) = clip {
                                st_paste_mid.update(cx, |s, cx| {
                                    s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                                });
                            }
                        })
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            let sel_txt = selected_ctx.clone();
                            let out_txt = all_output_ctx.clone();
                            let st_paste = st_term_ctx.clone();
                            let st_sel_all = st_term_ctx.clone();
                            let st_rst = st_term_ctx.clone();
                            let st_clr = st_term_ctx.clone();
                            let focus_after_paste = focus_ctx.clone();
                            let menu = ContextMenuBuilder::new("terminal-viewport")
                                .item_full(
                                    "term-copy",
                                    tr(locale, "Copy", "复制"),
                                    Some(LucideIcon::Copy),
                                    None,
                                    ContextMenuTone::Default,
                                    !has_selection,
                                    false,
                                    move |_, cx| {
                                        if !sel_txt.is_empty() {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                sel_txt.clone(),
                                            ));
                                        }
                                    },
                                )
                                .item(
                                    "term-paste",
                                    tr(locale, "Paste", "粘贴"),
                                    Some(LucideIcon::ClipboardPaste),
                                    move |window, cx| {
                                        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                                        let clip = cx
                                            .read_from_clipboard()
                                            .or_else(|| cx.read_from_primary())
                                            .and_then(|c| c.text());
                                        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                                        let clip =
                                            cx.read_from_clipboard().and_then(|c| c.text());
                                        if let Some(txt) = clip {
                                            st_paste.update(cx, |s, cx| {
                                                s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                                            });
                                        }
                                        window.focus(&focus_after_paste, cx);
                                    },
                                )
                                .item(
                                    "term-select-all",
                                    tr(locale, "Select all", "全选"),
                                    Some(LucideIcon::Check),
                                    move |_, cx| {
                                        st_sel_all.update(cx, |s, cx| {
                                            s.store.terminal_selection = Some(TerminalSelection {
                                                anchor: TerminalGridPos { row: 0, col: 0 },
                                                focus: TerminalGridPos {
                                                    row: last_line_row,
                                                    col: last_line_col,
                                                },
                                                dragging: false,
                                            });
                                            cx.notify();
                                        });
                                    },
                                )
                                .separator()
                                .item(
                                    "term-copy-all",
                                    tr(locale, "Copy all", "复制全部"),
                                    Some(LucideIcon::Copy),
                                    move |_, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            out_txt.clone(),
                                        ));
                                    },
                                )
                                .item(
                                    "term-clear",
                                    tr(locale, "Clear", "清空"),
                                    Some(LucideIcon::RefreshCw),
                                    move |_, cx| {
                                        st_clr.update(cx, |s, cx| {
                                            s.clear_active_terminal(cx);
                                        });
                                    },
                                )
                                .item(
                                    "term-restart",
                                    tr(locale, "Restart", "重启"),
                                    Some(LucideIcon::RotateCcw),
                                    move |_, cx| {
                                        st_rst.update(cx, |s, cx| {
                                            s.restart_active_terminal_pty(cx);
                                        });
                                    },
                                );
                            open_context_menu(&st_term_ctx, ev.position, menu, window, cx);
                        })
                        .child(
                            v_flex()
                                .id("alacritty-grid-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .track_scroll(terminal_scroll)
                                .on_scroll(move |ev: &ScrollEvent, _, cx| {
                                    let dy = f32::from(ev.delta.pixel_delta(px(24.0)).y);
                                    let max_y = f32::from(scroll_wheel.max_offset().y);
                                    let off_y = f32::from(scroll_wheel.offset().y);
                                    st_wheel.update(cx, |s, cx| {
                                        let next = evaluate_terminal_scroll_wheel(
                                            s.store.terminal_auto_scroll,
                                            dy,
                                            max_y,
                                            off_y,
                                        );
                                        if s.store.terminal_auto_scroll != next {
                                            s.store.terminal_auto_scroll = next;
                                            cx.notify();
                                        }
                                    });
                                })
                                .pl(px(TERM_PAD_LEFT))
                                .pr(px(14.0))
                                .py(px(TERM_PAD_TOP))
                                .font_family(palette.mono_font_family)
                                .children(lines.into_iter().enumerate().map(|(line_idx, line)| {
                                    let cursor_col_on_row = cursor
                                        .filter(|(row, _)| *row == line_idx)
                                        .map(|(_, col)| col);
                                    let line_len = line_lengths.get(line_idx).copied().unwrap_or(0);
                                    let selected_cols = selection
                                        .and_then(|sel| sel.row_col_range(line_idx, line_len));
                                    render_terminal_line(
                                        line.spans,
                                        cursor_col_on_row,
                                        selected_cols,
                                        grid_focused,
                                        mono_font_px,
                                        row_min_h,
                                        sel_bg,
                                        palette,
                                    )
                                })),
                        ),
                )
                .vertical_scrollbar(terminal_scroll)
                .when(!auto_scroll, |wrap| {
                    wrap.child(
                        div()
                            .absolute()
                            .bottom_3()
                            .right_4()
                            .child(
                                action_button(
                                    "term-scroll-bottom",
                                    tr(locale, "Bottom", "回到底部"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(
                                    Icon::new(LucideIcon::ArrowDown)
                                        .size(palette.controls.icon_sm),
                                )
                                .on_click(move |_, _, cx| {
                                    st_jump.update(cx, |s, cx| {
                                        s.store.terminal_auto_scroll = true;
                                        s.store.pending_smooth_terminal_scroll_to_bottom = true;
                                        cx.notify();
                                    });
                                    cx.refresh_windows();
                                }),
                            ),
                    )
                })
                .test_support(),
        )
}

fn char_display_width(c: char) -> usize {
    let cp = c as u32;
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    ) {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

fn point_to_grid_pos(
    pos: Point<Pixels>,
    vp_bounds: Bounds<Pixels>,
    scroll_off: Point<Pixels>,
    cell_w: f32,
    row_h: f32,
    line_texts: &[String],
    floor_col: bool,
) -> TerminalGridPos {
    if line_texts.is_empty() {
        return TerminalGridPos { row: 0, col: 0 };
    }
    let rel_y =
        f32::from(pos.y) - f32::from(vp_bounds.origin.y) - TERM_PAD_TOP - f32::from(scroll_off.y);
    let row = (rel_y / row_h.max(1.0))
        .floor()
        .max(0.0)
        .min((line_texts.len() - 1) as f32) as usize;
    let rel_x = (f32::from(pos.x) - f32::from(vp_bounds.origin.x) - TERM_PAD_LEFT).max(0.0);
    let target_cells = rel_x / cell_w.max(1.0);
    let line_text = line_texts.get(row).map(String::as_str).unwrap_or("");
    let mut acc_cells = 0.0_f32;
    let mut char_count = 0usize;
    for (char_idx, ch) in line_text.chars().enumerate() {
        char_count = char_idx + 1;
        let w = char_display_width(ch) as f32;
        let cutoff = if floor_col {
            acc_cells + w
        } else {
            acc_cells + w * 0.5
        };
        if target_cells < cutoff {
            return TerminalGridPos { row, col: char_idx };
        }
        acc_cells += w;
    }
    TerminalGridPos {
        row,
        col: char_count,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_terminal_line(
    spans: Vec<TerminalSpan>,
    cursor_col: Option<usize>,
    selected_cols: Option<(usize, usize)>,
    grid_focused: bool,
    mono_font_px: Pixels,
    row_min_h: Pixels,
    sel_bg: gpui_kit::Hsla,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let mut row = h_flex()
        .h(row_min_h)
        .items_center()
        .text_size(mono_font_px);

    let mut cur_col = 0usize;
    let mut cursor_rendered = false;

    for span in spans {
        let char_count = span.text.chars().count();
        let span_start = cur_col;
        let span_end = cur_col + char_count;
        cur_col = span_end;

        let cursor_in_span = cursor_col
            .filter(|&c| !cursor_rendered && c >= span_start && c < span_end)
            .map(|c| c - span_start);
        let sel_in_span = selected_cols.and_then(|(sf, st)| {
            if span_end > sf && span_start < st {
                Some((sf.saturating_sub(span_start), (st - span_start).min(char_count)))
            } else {
                None
            }
        });

        match (cursor_in_span, sel_in_span) {
            (None, None) => {
                row = row.child(render_span_text(&span, span.text.clone(), None, palette));
            }
            (None, Some((lf, lt))) => {
                let (before, mid, after) = slice_char_range(&span.text, lf, lt);
                if !before.is_empty() {
                    row = row.child(render_span_text(&span, before, None, palette));
                }
                if !mid.is_empty() {
                    row = row.child(render_span_text(&span, mid, Some(sel_bg), palette));
                }
                if !after.is_empty() {
                    row = row.child(render_span_text(&span, after, None, palette));
                }
            }
            (Some(c_idx), sel_opt) => {
                let is_selected_at = |idx: usize| sel_opt.is_some_and(|(sf, st)| idx >= sf && idx < st);
                let (before, cell_ch, after) = split_at_char(&span.text, c_idx);
                if !before.is_empty() {
                    row = push_subspan_with_selection(
                        row,
                        &span,
                        before,
                        0,
                        sel_opt,
                        sel_bg,
                        palette,
                    );
                }
                let cursor_sel = is_selected_at(c_idx).then_some(sel_bg);
                let _ = cursor_sel;
                row = row.child(render_cursor_cell(cell_ch, grid_focused, palette));
                if !after.is_empty() {
                    row = push_subspan_with_selection(
                        row,
                        &span,
                        after,
                        c_idx + 1,
                        sel_opt,
                        sel_bg,
                        palette,
                    );
                }
                cursor_rendered = true;
            }
        }
    }

    if let Some(target_col) = cursor_col
        && !cursor_rendered
    {
        if target_col > cur_col {
            let pad = " ".repeat(target_col - cur_col);
            row = row.child(div().whitespace_nowrap().child(pad));
        }
        row = row.child(render_cursor_cell(" ", grid_focused, palette));
    }

    row
}

fn push_subspan_with_selection(
    mut row: gpui_kit::Div,
    span: &TerminalSpan,
    text: &str,
    base_idx: usize,
    sel_opt: Option<(usize, usize)>,
    sel_bg: gpui_kit::Hsla,
    palette: &DesktopPalette,
) -> gpui_kit::Div {
    let len = text.chars().count();
    let Some((sf, st)) = sel_opt else {
        return row.child(render_span_text(span, text.to_owned(), None, palette));
    };
    let end_idx = base_idx + len;
    if end_idx <= sf || base_idx >= st {
        return row.child(render_span_text(span, text.to_owned(), None, palette));
    }
    let lf = sf.saturating_sub(base_idx);
    let lt = (st - base_idx).min(len);
    let (before, mid, after) = slice_char_range(text, lf, lt);
    if !before.is_empty() {
        row = row.child(render_span_text(span, before, None, palette));
    }
    if !mid.is_empty() {
        row = row.child(render_span_text(span, mid, Some(sel_bg), palette));
    }
    if !after.is_empty() {
        row = row.child(render_span_text(span, after, None, palette));
    }
    row
}

fn slice_char_range(s: &str, from_char: usize, to_char: usize) -> (String, String, String) {
    let mut start_byte = s.len();
    let mut end_byte = s.len();
    for (ci, (bi, _)) in s.char_indices().enumerate() {
        if ci == from_char {
            start_byte = bi;
        }
        if ci == to_char {
            end_byte = bi;
            break;
        }
    }
    if from_char >= to_char {
        return (s.to_owned(), String::new(), String::new());
    }
    (
        s[..start_byte].to_owned(),
        s[start_byte..end_byte].to_owned(),
        s[end_byte..].to_owned(),
    )
}

fn split_at_char(s: &str, char_idx: usize) -> (&str, &str, &str) {
    let mut iter = s.char_indices();
    if let Some((start, ch)) = iter.nth(char_idx) {
        let end = start + ch.len_utf8();
        (&s[..start], &s[start..end], &s[end..])
    } else {
        (s, " ", "")
    }
}

fn is_powerline_glyph_run(text: &str) -> bool {
    let mut has_pl = false;
    for c in text.chars() {
        if ('\u{E0B0}'..='\u{E0D7}').contains(&c) {
            has_pl = true;
        } else if c != ' ' {
            return false;
        }
    }
    has_pl
}

fn render_span_text(
    span: &TerminalSpan,
    text: String,
    selection_bg: Option<Hsla>,
    palette: &DesktopPalette,
) -> gpui_kit::Div {
    let (fg, bg_opt) =
        palette.terminal_cell_colors(span.fg, span.bg, is_powerline_glyph_run(&text));
    let mut el = div()
        .whitespace_nowrap()
        .text_color(if span.dim { fg.opacity(0.65) } else { fg })
        .child(text);
    if let Some(bg) = selection_bg.or(bg_opt) {
        el = el.bg(bg);
    }
    if span.bold {
        el = el.font_weight(gpui_kit::FontWeight::BOLD);
    }
    el
}

fn render_cursor_cell(cell: &str, focused: bool, palette: &DesktopPalette) -> impl IntoElement {
    let text = if cell.is_empty() {
        " ".to_string()
    } else {
        cell.to_string()
    };
    if focused {
        div()
            .whitespace_nowrap()
            .rounded(px(2.0))
            .bg(palette.accent)
            .text_color(palette.on_accent)
            .child(text)
    } else {
        div()
            .whitespace_nowrap()
            .rounded(px(2.0))
            .border_1()
            .border_color(palette.text_muted)
            .text_color(palette.text_primary)
            .child(text)
    }
}
