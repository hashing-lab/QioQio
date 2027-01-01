//! Dynamic multi-column structured Table view (`AssetViewMode::Table`) for browsing,
//! filtering by arbitrary `attrs_json` values, focusing N-hop subgraphs, and exporting CSV/JSONL.

use gpui_kit::{FontWeight, MouseButton};
use qioqio_assets::{AssetRecord, AssetSortOrder, Sensitivity};
use serde_json::Value;

use super::super::*;
use super::{badge_pill, kind_icon, kind_label, scope_label};
use crate::state::{AssetScopeFilter, DeleteConfirmTarget};
use crate::ui::controls::{
    ControlSize, ControlTone, FLOATING_BUBBLE_PADDING, action_button, bubble_menu_row,
    bubble_section_heading, icon_button, style_floating_bubble,
};
use crate::ui::motion;

fn format_attr_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(arr) => arr
            .iter()
            .map(format_attr_cell)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn short_timestamp(ts: &str) -> String {
    let trimmed = ts.trim();
    if trimmed.len() >= 16 {
        trimmed[..16].replace('T', " ")
    } else {
        trimmed.to_owned()
    }
}

fn entity_subtype_of(rec: &AssetRecord) -> Option<String> {
    rec.attrs_json
        .get("type")
        .or_else(|| rec.attrs_json.get("entity_type"))
        .and_then(|v| match v {
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            _ => None,
        })
}

pub(super) fn render_assets_table_view(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let a = &store.assets;
    let items = a.items.clone();
    let total_matching = a.total_matching;
    let show_scope_col = a.scope_filter == AssetScopeFilter::All;
    let show_checkboxes = a.multi_select_mode || !a.selected_asset_ids.is_empty();
    let attr_cols = store.effective_table_attr_columns();
    let all_attr_keys = a.discovered_attr_keys.clone();
    let sort_order = a.sort_order;
    let table_min_w = 210.0
        + 110.0
        + if show_checkboxes { 28.0 } else { 0.0 }
        + if show_scope_col { 72.0 } else { 0.0 }
        + (attr_cols.len() as f32 * 124.0)
        + 116.0
        + 82.0
        + 72.0;

    let st_csv = app_state.clone();
    let st_jsonl = app_state.clone();
    let st_cols = app_state.clone();
    let st_sort_title = app_state.clone();
    let st_sort_kind = app_state.clone();
    let st_sort_updated = app_state.clone();
    let st_more = app_state.clone();

    let count_summary = match locale {
        Locale::ZhCn => format!("显示 {} / 共 {} 条", items.len(), total_matching),
        Locale::EnUs => format!("Showing {} of {}", items.len(), total_matching),
    };

    let cols_for_pop = all_attr_keys.clone();
    let visible_for_pop = attr_cols.clone();
    let cols_popover = FloatingPopover::new("assets-table-cols-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .trigger(
            action_button(
                "assets-table-cols-btn",
                tr(locale, "Columns", "列配置"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(LucideIcon::SlidersHorizontal)),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_inner = st_cols.clone();
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .id("assets-table-cols-menu")
                        .w(px(210.0))
                        .max_h(px(300.0))
                        .overflow_y_scrollbar()
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Attribute Columns", "动态属性列"),
                            &pal,
                        ))
                        .when(cols_for_pop.is_empty(), |col| {
                            col.child(
                                div()
                                    .px_2()
                                    .py_1p5()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "No structured attributes discovered yet.",
                                        "当前数据集暂无结构化属性列。",
                                    )),
                            )
                        })
                        .children(cols_for_pop.iter().map(|key| {
                            let is_vis = visible_for_pop.iter().any(|k| k == key);
                            let k_click = key.clone();
                            let st_k = st_inner.clone();
                            let _p = pop.clone();
                            bubble_menu_row(
                                ElementId::Name(format!("assets-col-toggle-{key}").into()),
                                None,
                                key.clone(),
                                None,
                                None,
                                is_vis,
                                Some(pal.mono_font_family),
                                &pal,
                                move |_, cx| {
                                    let k = k_click.clone();
                                    st_k.update(cx, |s, cx| {
                                        s.store.toggle_table_attr_column(&k);
                                        cx.notify();
                                    });
                                },
                            )
                        })),
                    &pal,
                ),
                "anim-assets-table-cols-menu",
                Placement::Bottom,
            )
        });

    v_flex()
        .id("assets-table-view")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .p_3()
        .gap_2()
        // Table action strip: count, active attr filter chips, Columns picker, CSV/JSONL export
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_muted)
                                .child(count_summary),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(cols_popover)
                        .child(
                            action_button(
                                "assets-export-csv-btn",
                                tr(locale, "Export CSV", "导出 CSV"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Download))
                            .disabled(items.is_empty())
                            .on_click(move |_, _, cx| {
                                let dir = st_csv
                                    .read(cx)
                                    .store
                                    .active_workdir()
                                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                                let rx = cx.prompt_for_new_path(&dir, Some("assets-export.csv"));
                                let weak = st_csv.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let _ = weak.update(cx, |s, cx| {
                                            let _ = s.store.export_visible_assets_structured(
                                                &dest, false, false,
                                            );
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        )
                        .child(
                            action_button(
                                "assets-export-jsonl-btn",
                                tr(locale, "JSONL", "导出 JSONL"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(items.is_empty())
                            .on_click(move |_, _, cx| {
                                let dir = st_jsonl
                                    .read(cx)
                                    .store
                                    .active_workdir()
                                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                                let rx = cx.prompt_for_new_path(&dir, Some("assets-export.jsonl"));
                                let weak = st_jsonl.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let _ = weak.update(cx, |s, cx| {
                                            let _ = s.store.export_visible_assets_structured(
                                                &dest, true, false,
                                            );
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        ),
                ),
        )
        // Table Container (horizontal + vertical scrolling so wide attribute columns never clip)
        .child(
            div()
                .id("assets-table-hscroll")
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .rounded_lg()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .overflow_x_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .min_w(px(table_min_w))
                        .h_full()
                        .min_h_0()
                        // Header Row
                        .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(pal.bg_canvas)
                        .rounded_tl(px(7.0))
                        .rounded_tr(px(7.0))
                        .border_b_1()
                        .border_color(pal.border_subtle)
                        .text_size(pal.fonts.micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_muted)
                        .when(show_checkboxes, |r| r.child(div().w(px(20.0)).flex_shrink_0()))
                        .child(
                            div()
                                .id("assets-tbl-hdr-title")
                                .w(px(210.0))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    st_sort_title.update(cx, |s, cx| {
                                        s.store.set_assets_sort_order(AssetSortOrder::TitleAsc);
                                        cx.notify();
                                    });
                                })
                                .child(format!(
                                    "{}{}",
                                    tr(locale, "Title", "标题"),
                                    if sort_order == AssetSortOrder::TitleAsc {
                                        " ↑"
                                    } else {
                                        ""
                                    }
                                )),
                        )
                        .child(
                            div()
                                .id("assets-tbl-hdr-type")
                                .w(px(110.0))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    st_sort_kind.update(cx, |s, cx| {
                                        s.store.set_assets_sort_order(AssetSortOrder::KindAsc);
                                        cx.notify();
                                    });
                                })
                                .child(format!(
                                    "{}{}",
                                    tr(locale, "Type", "类型"),
                                    if sort_order == AssetSortOrder::KindAsc {
                                        " ↑"
                                    } else {
                                        ""
                                    }
                                )),
                        )
                        .when(show_scope_col, |row| {
                            row.child(
                                div()
                                    .w(px(64.0))
                                    .flex_shrink_0()
                                    .child(tr(locale, "Scope", "层级")),
                            )
                        })
                        .children(attr_cols.iter().map(|col_name| {
                            div()
                                .flex_1()
                                .min_w(px(96.0))
                                .font_family(pal.mono_font_family)
                                .truncate()
                                .child(col_name.clone())
                        }))
                        .child(
                            div()
                                .id("assets-tbl-hdr-updated")
                                .w(px(116.0))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    st_sort_updated.update(cx, |s, cx| {
                                        s.store.set_assets_sort_order(AssetSortOrder::UpdatedDesc);
                                        cx.notify();
                                    });
                                })
                                .child(format!(
                                    "{}{}",
                                    tr(locale, "Updated", "更新时间"),
                                    if sort_order == AssetSortOrder::UpdatedDesc {
                                        " ↓"
                                    } else {
                                        ""
                                    }
                                )),
                        )
                        .child(div().w(px(82.0)).flex_shrink_0()),
                )
                // Scrollable Rows
                .child(
                    div()
                        .id("assets-table-rows-scroll")
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .w_full()
                                .children(items.iter().enumerate().map(|(idx, rec)| {
                                    let selected = store.is_asset_selected(&rec.id);
                                    let id_click = rec.id.clone();
                                    let id_focus = rec.id.clone();
                                    let id_edit = rec.id.clone();
                                    let scope_rec = rec.scope;
                                    let del_target = DeleteConfirmTarget::for_asset(rec);
                                    let st_sel = app_state.clone();
                                    let st_ctx = app_state.clone();
                                    let rec_ctx = rec.clone();
                                    let path_ctx = store
                                        .resolved_asset_dir(rec.scope)
                                        .as_deref()
                                        .and_then(|root| rec.resolved_local_path(root));
                                    let st_focus = app_state.clone();
                                    let st_edit = app_state.clone();
                                    let st_del = app_state.clone();
                                    let subtype = entity_subtype_of(rec);

                                    h_flex()
                                        .id(ElementId::Name(format!("asset-tbl-row-{}", rec.id).into()))
                                        .w_full()
                                        .px_3()
                                        .py_1p5()
                                        .gap_2()
                                        .items_center()
                                        .cursor_pointer()
                                        .when(idx > 0, |r| {
                                            r.border_t_1().border_color(pal.border_subtle)
                                        })
                                        .bg(if selected {
                                            pal.accent_soft
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .hover(move |s| {
                                            s.bg(if selected {
                                                pal.accent_soft
                                            } else {
                                                pal.bg_row_hover
                                            })
                                        })
                                        .on_click(move |event, _, cx| {
                                            let id = id_click.clone();
                                            let mods = event.modifiers();
                                            let ctrl = mods.control || mods.platform;
                                            let shift = mods.shift;
                                            let dbl = event.click_count() >= 2;
                                            st_sel.update(cx, |s, cx| {
                                                if dbl {
                                                    s.store.start_editing_asset(&id);
                                                } else {
                                                    let eff_ctrl =
                                                        ctrl || s.store.assets.multi_select_mode;
                                                    s.store.handle_asset_item_click(
                                                        &id, eff_ctrl, shift,
                                                    );
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                            cx.stop_propagation();
                                            super::list_and_cards::open_asset_row_context_menu(
                                                &st_ctx,
                                                &rec_ctx,
                                                path_ctx.clone(),
                                                ev.position,
                                                locale,
                                                window,
                                                cx,
                                            );
                                        })
                                        .when(show_checkboxes, |row| {
                                            row.child(super::list_and_cards::render_select_checkbox_pub(
                                                app_state,
                                                &rec.id,
                                                selected,
                                                palette,
                                            ))
                                        })
                                        // Title cell
                                        .child(
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("asset-tbl-title-{}", rec.id).into(),
                                                ))
                                                .w(px(210.0))
                                                .flex_shrink_0()
                                                .min_w_0()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(kind_icon(rec.kind))
                                                        .size(pal.icon(13.0))
                                                        .text_color(pal.accent),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(pal.fonts.xs)
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(pal.text_primary)
                                                        .child(rec.title.clone()),
                                                )
                                                .when(rec.sensitivity == Sensitivity::Secret, |r| {
                                                    r.child(
                                                        Icon::new(LucideIcon::Lock)
                                                            .size(pal.icon(10.5))
                                                            .text_color(pal.danger),
                                                    )
                                                })
                                                .test_support(),
                                        )
                                        // Kind / Subtype cell
                                        .child(
                                            div()
                                                .w(px(110.0))
                                                .flex_shrink_0()
                                                .truncate()
                                                .child(badge_pill(
                                                    subtype
                                                        .as_deref()
                                                        .unwrap_or_else(|| kind_label(rec.kind, locale)),
                                                    pal.text_secondary,
                                                    pal.bg_canvas,
                                                    &pal,
                                                )),
                                        )
                                        // Scope cell
                                        .when(show_scope_col, |row| {
                                            row.child(
                                                div()
                                                    .w(px(64.0))
                                                    .flex_shrink_0()
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.text_muted)
                                                    .child(scope_label(rec.scope, locale)),
                                            )
                                        })
                                        // Dynamic attr_json cells (click value pill to filter; empty space still selects row)
                                        .children(attr_cols.iter().enumerate().map(|(cidx, col_key)| {
                                            let val_str = rec
                                                .attrs_json
                                                .get(col_key)
                                                .map(format_attr_cell)
                                                .unwrap_or_default();
                                            let has_val = !val_str.trim().is_empty();
                                            let k_f = col_key.clone();
                                            let v_f = val_str.clone();
                                            let st_af = app_state.clone();
                                            h_flex()
                                                .flex_1()
                                                .min_w(px(96.0))
                                                .items_center()
                                                .overflow_hidden()
                                                .child(if has_val {
                                                    div()
                                                        .id(ElementId::Name(
                                                            format!("tbl-cell-{}-{cidx}", rec.id)
                                                                .into(),
                                                        ))
                                                        .max_w_full()
                                                        .px_1()
                                                        .rounded_sm()
                                                        .font_family(pal.mono_font_family)
                                                        .text_size(pal.fonts.micro)
                                                        .text_color(pal.text_primary)
                                                        .truncate()
                                                        .hover(|s| {
                                                            s.bg(pal.accent_soft)
                                                                .text_color(pal.accent)
                                                        })
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| {
                                                                cx.stop_propagation();
                                                            },
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            cx.stop_propagation();
                                                            let k = k_f.clone();
                                                            let v = v_f.clone();
                                                            st_af.update(cx, |s, cx| {
                                                                s.store.toggle_assets_attr_filter(
                                                                    k, v,
                                                                );
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(val_str)
                                                        .test_support()
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .font_family(pal.mono_font_family)
                                                        .text_size(pal.fonts.micro)
                                                        .text_color(pal.text_muted.opacity(0.45))
                                                        .child("—")
                                                        .into_any_element()
                                                })
                                        }))
                                        // Updated timestamp
                                        .child(
                                            div()
                                                .w(px(116.0))
                                                .flex_shrink_0()
                                                .font_family(pal.mono_font_family)
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .truncate()
                                                .child(short_timestamp(&rec.updated_at)),
                                        )
                                        // Quick actions: Focus Subgraph, Edit, Delete
                                        .child(
                                            h_flex()
                                                .w(px(82.0))
                                                .flex_shrink_0()
                                                .justify_end()
                                                .gap_0p5()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(
                                                    icon_button(
                                                        ElementId::Name(
                                                            format!("tbl-focus-{}", rec.id).into(),
                                                        ),
                                                        LucideIcon::GitFork,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .tooltip(tr(
                                                        locale,
                                                        "Focus related subgraph (1-6 hops)",
                                                        "聚焦此实体的关联子树",
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        let id = id_focus.clone();
                                                        st_focus.update(cx, |s, cx| {
                                                            s.store.set_assets_focus_root(
                                                                scope_rec, id,
                                                            );
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                                .child(
                                                    icon_button(
                                                        ElementId::Name(
                                                            format!("tbl-edit-{}", rec.id).into(),
                                                        ),
                                                        LucideIcon::Pencil,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .tooltip(tr(locale, "Edit", "编辑"))
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        let id = id_edit.clone();
                                                        st_edit.update(cx, |s, cx| {
                                                            s.store.start_editing_asset(&id);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                                .child(
                                                    icon_button(
                                                        ElementId::Name(
                                                            format!("tbl-del-{}", rec.id).into(),
                                                        ),
                                                        LucideIcon::Trash,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .tooltip(tr(locale, "Delete", "删除"))
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        let target = del_target.clone();
                                                        st_del.update(cx, |s, cx| {
                                                            s.store.delete_confirm_modal =
                                                                Some(target);
                                                            cx.notify();
                                                        });
                                                    }),
                                                ),
                                        )
                                        .test_support()
                                }))
                                .when(items.len() < total_matching, |col| {
                                    let rem = total_matching.saturating_sub(items.len());
                                    col.child(
                                        h_flex()
                                            .w_full()
                                            .py_3()
                                            .justify_center()
                                            .child(
                                                action_button(
                                                    "assets-table-load-more",
                                                    match locale {
                                                        Locale::ZhCn => {
                                                            format!("加载更多（剩余 {rem} 条）")
                                                        }
                                                        Locale::EnUs => {
                                                            format!("Load more ({rem} remaining)")
                                                        }
                                                    },
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    st_more.update(cx, |s, cx| {
                                                        s.store.load_more_assets();
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    )
                                }),
                        ),
                ),
                ),
        )
        .test_support()
        .into_any_element()
}
