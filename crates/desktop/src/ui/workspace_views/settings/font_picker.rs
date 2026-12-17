use gpui_kit::EntityInputHandler as _;
use gpui_kit::base::InteractiveElementExt as _;

use super::super::*;
use crate::theme::{
    UiFontRole, build_font_picker_sections, cached_font_inventory, refresh_font_inventory,
};
use crate::ui::motion;

const MAX_UNFILTERED_INSTALLED_ROWS: usize = 80;

pub(super) fn build_font_picker_popover(
    app_state: &Entity<AppState>,
    role: UiFontRole,
    trigger_label: &str,
    is_open: bool,
    search_input: &Entity<InputState>,
    palette: &DesktopPalette,
) -> AnyElement {
    let (trigger_id, popover_id) = match role {
        UiFontRole::Latin => ("set-ui-latin-font-btn", "set-ui-latin-font-popover"),
        UiFontRole::Cjk => ("set-ui-cjk-font-btn", "set-ui-cjk-font-popover"),
    };
    let app = app_state.clone();
    let st_open = app_state.clone();
    let search_in = search_input.clone();
    let pal = *palette;

    FloatingPopover::new(popover_id)
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .open(is_open)
        .on_open_change(move |open, _, cx| {
            st_open.update(cx, |s, cx| {
                let target = open.then_some(role);
                if s.store.ui_font_picker_target != target {
                    s.store.ui_font_picker_target = target;
                    s.store.ui_font_picker_focus_index = None;
                    if *open {
                        s.store.ui_font_picker_query.clear();
                    }
                    cx.notify();
                }
            });
        })
        .trigger(select_trigger(
            trigger_id,
            None,
            trigger_label.to_owned(),
            px(228.0),
            palette,
        ))
        .content(move |_, window, cx| {
            let scroll = window
                .use_keyed_state((ElementId::Name(popover_id.into()), "font-scroll"), cx, |_, _| {
                    gpui_kit::ScrollHandle::new()
                })
                .read(cx)
                .clone();
            let pop = cx.entity();
            let store = &app.read(cx).store;
            let locale = store.active_locale();
            let query = store.ui_font_picker_query.clone();
            let current_selected = match role {
                UiFontRole::Latin => store.config.ui_typography.latin_font_family.clone(),
                UiFontRole::Cjk => store.config.ui_typography.cjk_font_family.clone(),
            };
            let inventory = cached_font_inventory(cx);
            let sections = build_font_picker_sections(role, &query, &inventory);
            let show_cap =
                query.trim().is_empty() && sections.installed.len() > MAX_UNFILTERED_INSTALLED_ROWS;
            let visible_installed: Vec<String> = if show_cap {
                sections
                    .installed
                    .iter()
                    .take(MAX_UNFILTERED_INSTALLED_ROWS)
                    .cloned()
                    .collect()
            } else {
                sections.installed.clone()
            };
            let hidden_installed = sections.installed.len().saturating_sub(visible_installed.len());

            let mut flat_items: Vec<String> = Vec::with_capacity(
                sections.recommended.len() + visible_installed.len(),
            );
            flat_items.extend(sections.recommended.iter().cloned());
            flat_items.extend(visible_installed.iter().cloned());
            let focus_idx = store
                .ui_font_picker_focus_index
                .filter(|&idx| idx < flat_items.len());

            let st_keys = app.clone();
            let scroll_keys = scroll.clone();
            let recommended_count = sections.recommended.len();
            let pop_keys = pop.clone();
            let flat_for_keys = flat_items.clone();
            let st_refresh = app.clone();
            let st_auto = app.clone();
            let pop_auto = pop.clone();
            let search_el = search_in.clone();
            let search_keys = search_in.clone();
            let sample_text = match role {
                UiFontRole::Latin => "Aa Bb",
                UiFontRole::Cjk => "中文 Aa",
            };

            let mut list_col = v_flex().p_1().gap_0p5().child(select_menu_row(
                "set-font-picker-auto",
                None,
                tr(locale, "Auto · Platform Default", "自动 · 平台默认"),
                None,
                current_selected.is_none(),
                None,
                &pal,
                move |window, cx| {
                    st_auto.update(cx, |s, cx| {
                        match role {
                            UiFontRole::Latin => s.store.set_ui_latin_font(None),
                            UiFontRole::Cjk => s.store.set_ui_cjk_font(None),
                        }
                        s.store.ui_font_picker_target = None;
                        cx.notify();
                    });
                    pop_auto.update(cx, |p, cx| p.dismiss(window, cx));
                },
            ));

            let mut running_idx = 0usize;
            if !sections.recommended.is_empty() {
                list_col = list_col.child(
                    div()
                        .px_2p5()
                        .pt_2()
                        .pb_1()
                        .text_size(pal.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "Recommended", "推荐字体")),
                );
                for (i, fam) in sections.recommended.iter().enumerate() {
                    let flat_i = running_idx;
                    running_idx += 1;
                    list_col = list_col.child(render_font_picker_row(
                        ElementId::Name(format!("set-font-picker-rec-{i}").into()),
                        fam,
                        Some(sample_text),
                        current_selected
                            .as_deref()
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(fam)),
                        focus_idx == Some(flat_i),
                        role,
                        &app,
                        &pop,
                        &pal,
                    ));
                }
            }

            if !visible_installed.is_empty() {
                list_col = list_col.child(
                    div()
                        .px_2p5()
                        .pt_2()
                        .pb_1()
                        .text_size(pal.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "Installed Fonts", "已安装字体")),
                );
                for (i, fam) in visible_installed.iter().enumerate() {
                    let flat_i = running_idx;
                    running_idx += 1;
                    list_col = list_col.child(render_font_picker_row(
                        ElementId::Name(format!("set-font-picker-inst-{i}").into()),
                        fam,
                        None,
                        current_selected
                            .as_deref()
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(fam)),
                        focus_idx == Some(flat_i),
                        role,
                        &app,
                        &pop,
                        &pal,
                    ));
                }
            }

            if sections.recommended.is_empty() && visible_installed.is_empty() {
                list_col = list_col.child(
                    div()
                        .px_3()
                        .py_4()
                        .text_center()
                        .text_size(pal.fonts.xs)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "No matching installed fonts", "未找到匹配的已安装字体")),
                );
            } else if hidden_installed > 0 {
                list_col = list_col.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(match locale {
                            Locale::ZhCn => {
                                format!("输入关键词继续筛选其余 {hidden_installed} 个已安装字体…")
                            }
                            Locale::EnUs => {
                                format!("Type to search {hidden_installed} more installed fonts…")
                            }
                        }),
                );
            }

            let app_font_search = app.clone();
            motion::animate_popover(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("set-font-picker-panel")
                        .w(px(304.0))
                        .overflow_hidden()
                    .capture_key_down(move |ev: &gpui_kit::KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        // The list still represents the last committed search
                        // while the OS input method is choosing a candidate.
                        if matches!(key, "down" | "up" | "enter" | "escape")
                            && search_keys.update(cx, |input, cx| {
                                input.marked_text_range(window, cx).is_some()
                            })
                        {
                            return;
                        }
                        if key == "down" || key == "up" {
                            let len = flat_for_keys.len();
                            st_keys.update(cx, |s, cx| {
                                if len == 0 {
                                    s.store.ui_font_picker_focus_index = None;
                                    return;
                                }
                                let next = match (key, s.store.ui_font_picker_focus_index) {
                                    ("down", None) => 0,
                                    ("down", Some(i)) => (i + 1).min(len - 1),
                                    ("up", None) => len - 1,
                                    ("up", Some(i)) => i.saturating_sub(1),
                                    _ => 0,
                                };
                                s.store.ui_font_picker_focus_index = Some(next);
                                // Skip the Auto row and the section headings, which
                                // are scroll children but not keyboard options.
                                let extra_heading =
                                    usize::from(recommended_count > 0 && next >= recommended_count);
                                scroll_keys.scroll_to_item(next + 2 + extra_heading);
                                cx.notify();
                            });
                            cx.stop_propagation();
                        } else if key == "enter" && !flat_for_keys.is_empty() {
                            let chosen = st_keys.update(cx, |s, cx| {
                                let idx = s
                                    .store
                                    .ui_font_picker_focus_index
                                    .filter(|&i| i < flat_for_keys.len())
                                    .unwrap_or(0);
                                let fam = flat_for_keys[idx].clone();
                                match role {
                                    UiFontRole::Latin => s.store.set_ui_latin_font(Some(fam.clone())),
                                    UiFontRole::Cjk => s.store.set_ui_cjk_font(Some(fam.clone())),
                                }
                                s.store.ui_font_picker_target = None;
                                s.store.ui_font_picker_focus_index = None;
                                cx.notify();
                                fam
                            });
                            let _ = chosen;
                            pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                            cx.stop_propagation();
                        } else if key == "escape" {
                            st_keys.update(cx, |s, cx| {
                                s.store.ui_font_picker_target = None;
                                s.store.ui_font_picker_focus_index = None;
                                cx.notify();
                            });
                            pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .gap_1p5()
                            .items_center()
                            .border_b_1()
                            .border_color(pal.border_subtle)
                            .child(
                                Icon::new(LucideIcon::Search)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.text_muted),
                            )
                            .child(
                                div()
                                    .id("set-font-picker-search")
                                    .flex_1()
                                    .min_w_0()
                                    .child(with_input_edit_context_menu(
                                        Input::new(&search_el)
                                            .appearance(false)
                                            .bordered(false)
                                            .small(),
                                        &search_el,
                                        &app_font_search,
                                    ))
                                    .test_support(),
                            )
                            .child(
                                icon_button(
                                    "set-font-picker-refresh",
                                    LucideIcon::RefreshCw,
                                    ControlSize::Compact,
                                    &pal,
                                )
                                .tooltip(tr(locale, "Refresh font list", "刷新系统字体列表"))
                                .on_click(move |_, _, cx| {
                                    let inv = refresh_font_inventory(cx);
                                    st_refresh.update(cx, |s, cx| {
                                        s.store.font_inventory_generation = inv.generation;
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .max_h(px(280.0))
                            .overflow_hidden()
                            .child(
                                gpui_kit::base::ScrollBounce::new(
                                    (ElementId::Name(popover_id.into()), "font-scroll-bounce"),
                                    &scroll,
                                    list_col
                                        .id("set-font-picker-scroll")
                                        .w_full()
                                        .max_h(px(280.0))
                                        .overflow_y_scroll()
                                        .lock_scroll_axis()
                                        .track_scroll(&scroll),
                                ),
                            )
                            .child(crate::ui::controls::scroll_bottom_fade(
                                &scroll,
                                pal.bg_surface_elevated,
                                px(crate::ui::controls::FLOATING_BUBBLE_RADIUS - 1.0),
                            ))
                            .vertical_scrollbar(&scroll),
                    )
                    .test_support(),
                    &pal,
                ),
                "anim-ui-font-picker",
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_font_picker_row(
    id: ElementId,
    family: &str,
    sample: Option<&str>,
    selected: bool,
    kbd_focused: bool,
    role: UiFontRole,
    app_state: &Entity<AppState>,
    pop: &Entity<gpui_kit::component::popover::PopoverState>,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let fam_owned = family.to_owned();
    let fam_click = fam_owned.clone();
    let st = app_state.clone();
    let pop_row = pop.clone();

    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_h(pal.controls.compact_h)
        .px_2p5()
        .py_1()
        .gap_2()
        .items_center()
        .rounded(pal.controls.radius_sm)
        .bg(if selected {
            pal.bg_row_active
        } else if kbd_focused {
            pal.bg_row_hover
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(pal.action_hover()))
        .on_click(move |_, window, cx| {
            let chosen = fam_click.clone();
            st.update(cx, |s, cx| {
                match role {
                    UiFontRole::Latin => s.store.set_ui_latin_font(Some(chosen)),
                    UiFontRole::Cjk => s.store.set_ui_cjk_font(Some(chosen)),
                }
                s.store.ui_font_picker_target = None;
                s.store.ui_font_picker_focus_index = None;
                cx.notify();
            });
            pop_row.update(cx, |p, cx| p.dismiss(window, cx));
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(pal.fonts.xs)
                .font_weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(pal.text_primary)
                .child(fam_owned.clone()),
        )
        .when_some(sample, |row, txt| {
            row.child(
                div()
                    .flex_shrink_0()
                    .font_family(fam_owned)
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(txt.to_owned()),
            )
        })
        .when(selected, |row| {
            row.child(
                Icon::new(LucideIcon::Check)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.accent),
            )
        })
        .test_support()
        .into_any_element()
}
