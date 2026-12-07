use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};

use crate::domain::ToastLevel;
use crate::i18n::tr;
use crate::infra::terminal::{TerminalColor, encode_keystroke_to_pty};
use crate::state::AppState;
use crate::theme::T3Palette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

/// Minimalist Mac T3 Code `ThreadTerminalDrawer` (Images 5, 6, 7):
/// clean top hairline divider, flat 28px header (`tabs | PTY status | ^C | restart | clear | + | close`),
/// real `alacritty_terminal` ANSI grid backed by persistent `rightkit-pty`, and minimal prompt.
pub fn render_terminal_drawer(
    app_state: &Entity<AppState>,
    terminal_input: &Entity<InputState>,
    terminal_focus: &FocusHandle,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_idx = store.active_terminal_idx;
    let pty_shell = store
        .terminals
        .get(active_idx)
        .and_then(|t| t.pty_shell_name().map(str::to_string));
    let is_live_pty = pty_shell.is_some();
    let grid_focused = terminal_focus.is_focused(window);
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
    let plain_snapshot = store
        .terminals
        .get(active_idx)
        .map(crate::infra::terminal::EmbeddedTerminal::plain_text_snapshot)
        .unwrap_or_default();
    let tab_count = store.terminals.len();

    let st_add = app_state.clone();
    let st_ctrl_c = app_state.clone();
    let st_restart = app_state.clone();
    let st_clear = app_state.clone();
    let st_close = app_state.clone();
    let st_run = app_state.clone();
    let st_term_ctx = app_state.clone();
    let st_key = app_state.clone();
    let st_paste_mid = app_state.clone();
    let inp_run = terminal_input.clone();
    let inp_paste_mid = terminal_input.clone();
    let inp_paste_ctx = terminal_input.clone();
    let focus_click = terminal_focus.clone();
    let hide_tip = if cfg!(target_os = "macos") {
        tr(locale, "Hide Terminal (⌘J)", "隐藏终端 (⌘J)")
    } else {
        tr(locale, "Hide Terminal (Ctrl+J)", "隐藏终端 (Ctrl+J)")
    };

    v_flex()
        .relative()
        .size_full()
        .bg(palette.bg_terminal)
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
                            let st_mid_close = app_state.clone();
                            let st_tab_ctx = app_state.clone();
                            div()
                                .id(ElementId::Name(format!("term-tab-{idx}").into()))
                                .cursor_pointer()
                                .px_2()
                                .py(px(2.0))
                                .rounded_sm()
                                .text_size(palette.fs(11.0))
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
                                        s.ensure_active_terminal_pty(cx);
                                        cx.notify();
                                    });
                                })
                                .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                                    st_mid_close.update(cx, |s, cx| {
                                        s.store.close_terminal_tab(idx);
                                        cx.notify();
                                    });
                                })
                                .context_menu(move |menu, _, _| {
                                    let st_new = st_tab_ctx.clone();
                                    let st_clr = st_tab_ctx.clone();
                                    let st_cls = st_tab_ctx.clone();
                                    menu.item(
                                        PopupMenuItem::new(tr(
                                            locale,
                                            "New terminal tab",
                                            "新建终端标签页",
                                        ))
                                            .icon(Icon::new(LucideIcon::Plus))
                                            .on_click(move |_, _, cx| {
                                                st_new.update(cx, |s, cx| {
                                                    s.add_terminal_tab_live(cx);
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(tr(
                                            locale,
                                            "Clear terminal",
                                            "清空终端",
                                        ))
                                            .icon(Icon::new(LucideIcon::RefreshCw))
                                            .on_click(move |_, _, cx| {
                                                st_clr.update(cx, |s, cx| {
                                                    s.run_terminal_command_live("clear".into(), cx);
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(tr(
                                            locale,
                                            "Close tab",
                                            "关闭标签页",
                                        ))
                                            .icon(Icon::new(LucideIcon::X))
                                            .disabled(tab_count <= 1)
                                            .on_click(move |_, _, cx| {
                                                st_cls.update(cx, |s, cx| {
                                                    s.store.close_terminal_tab(idx);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                })
                                .child(title)
                        })),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .pr_1()
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(if is_live_pty {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(
                                            pty_shell
                                                .map(|s| format!("PTY · {s}"))
                                                .unwrap_or_else(|| {
                                                    tr(locale, "Demo", "演示").to_string()
                                                }),
                                        ),
                                ),
                        )
                        .when(is_live_pty, |row| {
                            row.child(
                                action_button(
                                    "term-ctrl-c",
                                    "^C",
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(
                                    locale,
                                    "Interrupt foreground process (Ctrl+C)",
                                    "中断前台进程 (Ctrl+C)",
                                ))
                                .on_click(move |_, _, cx| {
                                    st_ctrl_c.update(cx, |s, cx| {
                                        s.send_terminal_ctrl_c(cx);
                                    });
                                }),
                            )
                        })
                        .child(
                            icon_button(
                                "term-restart-pty",
                                LucideIcon::RotateCcw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(
                                locale,
                                "Restart interactive PTY shell",
                                "重启交互式 PTY Shell",
                            ))
                            .on_click(move |_, _, cx| {
                                st_restart.update(cx, |s, cx| {
                                    s.restart_active_terminal_pty(cx);
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "term-add-tab",
                                LucideIcon::Plus,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "New Terminal Tab", "新建终端标签页"))
                            .on_click(move |_, _, cx| {
                                st_add.update(cx, |s, cx| {
                                    s.add_terminal_tab_live(cx);
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "term-clear",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Clear Terminal", "清空终端"))
                            .on_click(move |_, _, cx| {
                                st_clear.update(cx, |s, cx| {
                                    s.run_terminal_command_live("clear".into(), cx);
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "term-drawer-hide",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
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
        // Alacritty Terminal Cell Grid Viewport (Direct PTY keyboard focus + Right-click + Middle-click paste)
        .child(
            v_flex()
                .id("alacritty-grid-wrap")
                .track_focus(terminal_focus)
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .when(grid_focused, |this| {
                    this.border_l_2().border_color(palette.accent)
                })
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.focus(&focus_click, cx);
                })
                .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                    // Let macOS Cmd shortcuts (Cmd+J, Cmd+C, Cmd+K, etc.) bubble normally;
                    // support Cmd+V / Ctrl+Shift+V paste straight into the live PTY.
                    if ev.keystroke.modifiers.platform {
                        if ev.keystroke.key == "v"
                            && let Some(txt) = cx.read_from_clipboard().and_then(|c| c.text())
                        {
                            st_key.update(cx, |s, cx| {
                                s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                            });
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if ev.keystroke.modifiers.control
                        && ev.keystroke.modifiers.shift
                        && ev.keystroke.key.eq_ignore_ascii_case("v")
                        && let Some(txt) = cx.read_from_clipboard().and_then(|c| c.text())
                    {
                        st_key.update(cx, |s, cx| {
                            s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                        });
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(bytes) = encode_keystroke_to_pty(
                        &ev.keystroke.key,
                        ev.keystroke.key_char.as_deref(),
                        ev.keystroke.modifiers.control,
                        ev.keystroke.modifiers.alt,
                    ) {
                        st_key.update(cx, |s, cx| {
                            s.send_terminal_pty_bytes(&bytes, cx);
                        });
                        cx.stop_propagation();
                    }
                })
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    // read_from_primary 仅存在于 Linux/FreeBSD（X11 主选择区），macOS 直接读剪贴板
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    let clip = cx
                        .read_from_primary()
                        .or_else(|| cx.read_from_clipboard())
                        .and_then(|c| c.text());
                    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                    let clip = cx.read_from_clipboard().and_then(|c| c.text());
                    if let Some(txt) = clip {
                        if is_live_pty {
                            st_paste_mid.update(cx, |s, cx| {
                                s.send_terminal_pty_bytes(txt.as_bytes(), cx);
                            });
                        } else {
                            let single_line = txt.replace(['\r', '\n'], " ");
                            inp_paste_mid.update(cx, |i, cx| {
                                let mut cur = i.value().to_string();
                                cur.push_str(&single_line);
                                i.set_value(cur, window, cx);
                            });
                        }
                    }
                })
                .context_menu(move |menu, _, _| {
                    let out_txt = plain_snapshot.clone();
                    let st_cp = st_term_ctx.clone();
                    let st_clr = st_term_ctx.clone();
                    let inp_p = inp_paste_ctx.clone();
                    menu.item(
                        PopupMenuItem::new(tr(
                            locale,
                            "Copy terminal output",
                            "复制终端输出",
                        ))
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(out_txt.clone()));
                                st_cp.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(
                                            locale,
                                            "Copied terminal output",
                                            "已复制终端输出",
                                        ),
                                        None,
                                    );
                                    cx.notify();
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr(locale, "Paste into prompt", "粘贴到输入框"))
                            .icon(Icon::new(LucideIcon::ClipboardPaste))
                            .on_click(move |_, window, cx| {
                                // read_from_primary 仅存在于 Linux/FreeBSD（X11 主选择区），macOS 直接读剪贴板
                                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                                let clip = cx
                                    .read_from_clipboard()
                                    .or_else(|| cx.read_from_primary())
                                    .and_then(|c| c.text());
                                #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                                let clip = cx.read_from_clipboard().and_then(|c| c.text());
                                if let Some(txt) = clip {
                                    let single_line = txt.replace(['\r', '\n'], " ");
                                    inp_p.update(cx, |i, cx| {
                                        let mut cur = i.value().to_string();
                                        cur.push_str(&single_line);
                                        i.set_value(cur, window, cx);
                                    });
                                }
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr(locale, "Clear terminal", "清空终端"))
                            .icon(Icon::new(LucideIcon::RefreshCw))
                            .on_click(move |_, _, cx| {
                                st_clr.update(cx, |s, cx| {
                                    s.run_terminal_command_live("clear".into(), cx);
                                });
                            }),
                    )
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px_4()
                        .pt_2p5()
                        .pb_1()
                        .gap_0p5()
                        .font_family(palette.mono_font_family)
                        .overflow_y_scrollbar()
                        .id("alacritty-grid-scroll")
                        .children(lines.into_iter().map(|line| {
                            h_flex()
                                .min_h(px(16.0))
                                .text_size(palette.fs(12.0))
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
                ),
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
                        .text_size(palette.fonts.xs)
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
                    action_button(
                        "term-run-btn",
                        "↵",
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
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
