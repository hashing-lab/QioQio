use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred,
    div, px,
};

use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    FLOATING_BUBBLE_PADDING, bubble_divider, style_floating_bubble,
};
use crate::ui::motion;

use super::{ContextMenuAction, ContextMenuEntry, ContextMenuTone, dismiss_context_menu};

fn entries_have_icon_column(entries: &[ContextMenuEntry]) -> bool {
    entries.iter().any(|entry| {
        matches!(
            entry,
            ContextMenuEntry::Item {
                icon: Some(_),
                ..
            } | ContextMenuEntry::Item { checked: true, .. }
                | ContextMenuEntry::Submenu { icon: Some(_), .. }
        )
    })
}

fn menu_highlight(palette: &DesktopPalette) -> gpui_kit::Hsla {
    // Menus sit on the elevated surface; in some themes the ordinary row-hover
    // token is that exact same color and would hide both input states.
    if palette.bg_row_hover == palette.bg_surface_elevated {
        palette.bg_row_active
    } else {
        palette.bg_row_hover
    }
}

#[allow(clippy::too_many_arguments)]
fn render_leaf_item_row(
    app_state: &Entity<AppState>,
    id: &gpui_kit::SharedString,
    label: &gpui_kit::SharedString,
    icon: Option<LucideIcon>,
    shortcut: Option<&gpui_kit::SharedString>,
    show_shortcut: bool,
    tone: ContextMenuTone,
    disabled: bool,
    checked: bool,
    on_select: &ContextMenuAction,
    is_selected: bool,
    has_icon_column: bool,
    is_submenu_child: bool,
    pal: DesktopPalette,
) -> AnyElement {
    let (text_color, icon_color, shortcut_color, hover_bg, active_bg) = if disabled {
        (
            pal.text_muted.opacity(0.55),
            pal.text_muted.opacity(0.45),
            pal.text_muted.opacity(0.40),
            gpui_kit::transparent_black(),
            gpui_kit::transparent_black(),
        )
    } else {
        match tone {
            ContextMenuTone::Default => (
                pal.text_primary,
                if is_selected {
                    pal.text_primary
                } else {
                    pal.text_secondary
                },
                pal.text_muted,
                menu_highlight(&pal),
                pal.bg_row_active,
            ),
            ContextMenuTone::Accent => (
                pal.accent,
                pal.accent,
                pal.accent.opacity(0.75),
                pal.accent_soft,
                pal.accent.opacity(0.18),
            ),
            ContextMenuTone::Danger => (
                pal.danger,
                pal.danger,
                pal.danger.opacity(0.75),
                pal.danger_soft,
                pal.danger.opacity(0.20),
            ),
        }
    };

    let row_id = ElementId::Name(format!("ctx-item-{id}").into());
    let st_click = app_state.clone();
    let st_hover = app_state.clone();
    let cb = Rc::clone(on_select);
    let shortcut_owned = shortcut.cloned();
    let shortcut_id = ElementId::Name(format!("ctx-shortcut-{id}").into());

    h_flex()
        .id(row_id)
        .w_full()
        .min_h(pal.controls.compact_h)
        .px(px(9.0))
        .py(px(4.5))
        .gap(px(9.0))
        .items_center()
        .map(crate::ui::controls::style_menu_row)
        .bg(if is_selected {
            hover_bg
        } else {
            gpui_kit::transparent_black()
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        let needs_update = st_hover
                            .read(cx)
                            .store
                            .active_context_menu
                            .as_ref()
                            .is_some_and(|m| {
                                if is_submenu_child {
                                    m.submenu_selected_index.is_some()
                                } else {
                                    m.selected_index.is_some() || m.open_submenu_index.is_some()
                                }
                            });
                        if needs_update {
                            st_hover.update(cx, |s, cx| {
                                if let Some(m) = s.store.active_context_menu.as_mut() {
                                    if is_submenu_child {
                                        m.submenu_selected_index = None;
                                    } else {
                                        m.selected_index = None;
                                        m.open_submenu_index = None;
                                        m.submenu_selected_index = None;
                                    }
                                    cx.notify();
                                }
                            });
                        }
                    }
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let restore = st_click.update(cx, |s, cx| {
                        let prev = s.store.active_context_menu.take();
                        cx.notify();
                        prev.and_then(|m| m.restore_focus)
                    });
                    if let Some(handle) = restore {
                        handle.focus(window, cx);
                    }
                    cb(window, cx);
                })
        })
        .when(disabled, gpui_kit::Styled::cursor_default)
        .when(has_icon_column, |el| {
            el.child(
                div()
                    .w(px(15.0))
                    .h(px(15.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(icon, |slot, ic| {
                        slot.child(Icon::new(ic).size(pal.icon(14.0)).text_color(icon_color))
                    })
                    .when(icon.is_none() && checked, |slot| {
                        slot.child(
                            Icon::new(LucideIcon::Check)
                                .size(pal.icon(13.5))
                                .text_color(pal.accent),
                        )
                    }),
            )
        })
        .child(
            crate::ui::controls::inline_label(label.clone(), pal.fonts.xs, &pal)
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(gpui_kit::FontWeight::NORMAL)
                .text_color(text_color),
        )
        .when(icon.is_some() && checked, |el| {
            el.child(
                div()
                    .ml_2()
                    .w(px(14.0))
                    .h(px(14.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(LucideIcon::Check)
                            .size(pal.icon(13.0))
                            .text_color(pal.accent),
                    ),
            )
        })
        .when_some(shortcut_owned, |el, sc| {
            let mut key = div()
                .ml_4()
                .flex_shrink_0()
                .text_size(pal.fonts.micro)
                .font_family(pal.mono_font_family)
                .text_color(shortcut_color)
                .child(sc);
            // The edit menu keeps this measured slot while shortcuts are
            // hidden, so a modifier never moves its hit targets.
            if show_shortcut {
                el.child(key.id(shortcut_id).test_support())
            } else {
                key.style().visibility = Some(gpui_kit::Visibility::Hidden);
                el.child(key)
            }
        })
        .test_support()
        .into_any_element()
}

fn render_submenu_bubble(
    app_state: &Entity<AppState>,
    sub_id: &gpui_kit::SharedString,
    generation: u64,
    entries: &[ContextMenuEntry],
    submenu_selected_index: Option<usize>,
    show_shortcuts: bool,
    pal: DesktopPalette,
) -> AnyElement {
    let has_icons = entries_have_icon_column(entries);
    let mut rows: Vec<AnyElement> = Vec::with_capacity(entries.len());
    for (child_ix, entry) in entries.iter().enumerate() {
        match entry {
            ContextMenuEntry::Separator => rows.push(bubble_divider(&pal)),
            ContextMenuEntry::Header(title) => rows.push(
                div()
                    .px(px(9.0))
                    .pt_1p5()
                    .pb_0p5()
                    .text_size(pal.fonts.micro)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(pal.text_muted)
                    .truncate()
                    .child(title.clone())
                    .into_any_element(),
            ),
            ContextMenuEntry::Item {
                id,
                label,
                icon,
                shortcut,
                tone,
                disabled,
                checked,
                on_select,
            } => {
                let is_sel = submenu_selected_index == Some(child_ix) && !*disabled;
                rows.push(render_leaf_item_row(
                    app_state,
                    id,
                    label,
                    *icon,
                    shortcut.as_ref().filter(|_| show_shortcuts),
                    show_shortcuts,
                    *tone,
                    *disabled,
                    *checked,
                    on_select,
                    is_sel,
                    has_icons,
                    true,
                    pal,
                ));
            }
            ContextMenuEntry::Submenu { .. } => {}
        }
    }

    let card = style_floating_bubble(
        v_flex()
            .id("qioqio-context-submenu")
            .occlude()
            .min_w(px(164.0))
            .max_w(px(240.0))
            .p(px(FLOATING_BUBBLE_PADDING))
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(rows)
            .test_support(),
        &pal,
    );
    let anim_id = ElementId::Name(format!("anim-ctx-sub-{sub_id}-{generation}").into());
    motion::animate_context_menu(card, anim_id).into_any_element()
}

/// Renders the active unified context menu (and any open cascading submenu) at the top deferred
/// layer of `DesktopShell`.
pub fn render_active_context_menu_overlay(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    let menu = store.active_context_menu.as_ref()?;

    let position = menu.position;
    let generation = menu.generation;
    let menu_id = menu.menu_id.clone();
    let selected_index = menu.selected_index;
    let open_submenu_index = menu.open_submenu_index;
    let submenu_selected_index = menu.submenu_selected_index;
    let focus_handle = menu.focus_handle.clone();
    let has_icon_column = entries_have_icon_column(&menu.entries);
    let show_shortcuts = crate::ui::shortcut_hints::ShortcutHints::for_window(window).any();
    let win_size = window.viewport_size();
    let flip_submenu_left = f32::from(position.x) + 440.0 > f32::from(win_size.width);

    let pal = *palette;
    let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.entries.len());

    for (ix, entry) in menu.entries.iter().enumerate() {
        match entry {
            ContextMenuEntry::Separator => {
                rows.push(bubble_divider(&pal));
            }
            ContextMenuEntry::Header(title) => {
                rows.push(
                    div()
                        .px(px(9.0))
                        .pt_1p5()
                        .pb_0p5()
                        .text_size(pal.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(title.clone())
                        .into_any_element(),
                );
            }
            ContextMenuEntry::Item {
                id,
                label,
                icon,
                shortcut,
                tone,
                disabled,
                checked,
                on_select,
            } => {
                let is_selected = selected_index == Some(ix) && !*disabled;
                rows.push(render_leaf_item_row(
                    app_state,
                    id,
                    label,
                    *icon,
                    shortcut.as_ref().filter(|_| show_shortcuts || menu_id == "input-edit-menu"),
                    show_shortcuts,
                    *tone,
                    *disabled,
                    *checked,
                    on_select,
                    is_selected,
                    has_icon_column,
                    false,
                    pal,
                ));
            }
            ContextMenuEntry::Submenu {
                id,
                label,
                icon,
                disabled,
                entries,
            } => {
                let is_open = open_submenu_index == Some(ix) && !*disabled;
                let is_selected = (selected_index == Some(ix) || is_open) && !*disabled;
                let text_color = if *disabled {
                    pal.text_muted.opacity(0.55)
                } else {
                    pal.text_primary
                };
                let icon_color = if *disabled {
                    pal.text_muted.opacity(0.45)
                } else if is_selected {
                    pal.text_primary
                } else {
                    pal.text_secondary
                };
                let row_id = ElementId::Name(format!("ctx-sub-{id}").into());
                let st_hover = app_state.clone();
                let st_click = app_state.clone();
                let is_disabled = *disabled;
                let item_icon = *icon;

                let submenu_layer = is_open.then(|| {
                    let bubble = render_submenu_bubble(
                        app_state,
                        id,
                        generation,
                        entries,
                        submenu_selected_index,
                        show_shortcuts,
                        pal,
                    );
                    // Snap the measured submenu too; a low parent row can run off the
                    // bottom even when the parent menu itself fits.
                    let bubble = anchored()
                        .snap_to_window_with_margin(px(8.0))
                        .child(bubble);
                    if flip_submenu_left {
                        div()
                            .absolute()
                            .right_full()
                            .top(px(-FLOATING_BUBBLE_PADDING))
                            .pr(px(4.0))
                            .child(bubble)
                    } else {
                        div()
                            .absolute()
                            .left_full()
                            .top(px(-FLOATING_BUBBLE_PADDING))
                            .pl(px(4.0))
                            .child(bubble)
                    }
                });

                rows.push(
                    div()
                        .relative()
                        .w_full()
                        .child(
                            h_flex()
                                .id(row_id)
                                .w_full()
                                .min_h(pal.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .bg(if is_selected {
                                    menu_highlight(&pal)
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .when(!is_disabled, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(menu_highlight(&pal)))
                                        .active(move |s| s.bg(pal.bg_row_active))
                                        .on_hover(move |hovered, _, cx| {
                                            if *hovered {
                                                let already_open = st_hover
                                                    .read(cx)
                                                    .store
                                                    .active_context_menu
                                                    .as_ref()
                                                    .is_some_and(|m| {
                                                        m.open_submenu_index == Some(ix)
                                                            && m.selected_index == Some(ix)
                                                    });
                                                if !already_open {
                                                    st_hover.update(cx, |s, cx| {
                                                        if let Some(m) =
                                                            s.store.active_context_menu.as_mut()
                                                        {
                                                            m.selected_index = Some(ix);
                                                            m.open_submenu_index = Some(ix);
                                                            m.submenu_selected_index = None;
                                                            cx.notify();
                                                        }
                                                    });
                                                }
                                            }
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            st_click.update(cx, |s, cx| {
                                                if let Some(m) =
                                                    s.store.active_context_menu.as_mut()
                                                {
                                                    m.selected_index = Some(ix);
                                                    m.open_submenu_index = Some(ix);
                                                    m.submenu_selected_index = None;
                                                    cx.notify();
                                                }
                                            });
                                        })
                                })
                                .when(is_disabled, gpui_kit::Styled::cursor_default)
                                .when(has_icon_column, |el| {
                                    el.child(
                                        div()
                                            .w(px(15.0))
                                            .h(px(15.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when_some(item_icon, |slot, ic| {
                                                slot.child(
                                                    Icon::new(ic)
                                                        .size(pal.icon(14.0))
                                                        .text_color(icon_color),
                                                )
                                            }),
                                    )
                                })
                                .child(
                                    crate::ui::controls::inline_label(label.clone(), pal.fonts.xs, &pal)
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui_kit::FontWeight::NORMAL)
                                        .text_color(text_color),
                                )
                                .child(
                                    Icon::new(LucideIcon::ChevronRight)
                                        .size(pal.icon(13.0))
                                        .text_color(if is_selected {
                                            pal.text_secondary
                                        } else {
                                            pal.text_muted
                                        }),
                                )
                                .test_support(),
                        )
                        .when_some(submenu_layer, gpui_kit::ParentElement::child)
                        .into_any_element(),
                );
            }
        }
    }

    let menu_card = style_floating_bubble(
        v_flex()
            .id("qioqio-context-menu")
            .track_focus(&focus_handle)
            .occlude()
            .min_w(px(152.0))
            .max_w(px(240.0))
            .p(px(FLOATING_BUBBLE_PADDING))
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // The flat dock switcher can contain more entries than fit in a short window.
            // Do not clip cascading submenus in other context menus.
            .when_some(menu.scroll.as_ref(), |panel, scroll| {
                panel.max_h((win_size.height - px(16.0)).max(px(1.0)))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
            })
            .children(rows)
            .test_support(),
        &pal,
    );

    let anim_id = ElementId::Name(format!("anim-ctx-{menu_id}-{generation}").into());
    let st_bd_left = app_state.clone();
    let st_bd_right = app_state.clone();

    Some(
        deferred(
            anchored()
                .position(gpui_kit::point(px(0.0), px(0.0)))
                .child(
                    div()
                        .id("qioqio-context-menu-backdrop")
                        .w(win_size.width)
                        .h(win_size.height)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            dismiss_context_menu(&st_bd_left, window, cx);
                        })
                        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            dismiss_context_menu(&st_bd_right, window, cx);
                        })
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .child(
                            anchored()
                                .position(position)
                                .snap_to_window_with_margin(px(8.0))
                                .anchor(Anchor::TopLeft)
                                .child(motion::animate_context_menu(menu_card, anim_id)),
                        ),
                ),
        )
        .with_priority(gpui_kit::base::POPUP_PRIORITY + 2)
        .into_any_element(),
    )
}
