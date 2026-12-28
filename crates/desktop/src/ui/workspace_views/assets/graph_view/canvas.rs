//! Interactive 2D GPUI Vector Topology Canvas (pan, cursor-anchored scroll zoom, node dragging,
//! double-click fit, right-click node menu, opaque edge pills, and search-match highlighting).

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::{
    Bounds, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    Pixels, ScrollEvent, Size, canvas, fill, point, px, size,
};
use qioqio_assets::{AssetGraphResult, AssetLink, LinkState, Sensitivity};

use super::layout::{
    NODE_H, NODE_W, PaintEdgeSpec, compute_edge_geometry, compute_layered_positions,
    cubic_bezier_eval, edge_stroke_color, link_state_colors, link_state_label, world_to_screen,
};
use crate::i18n::{Locale, tr};
use crate::state::{DeleteConfirmTarget, GraphDragState};
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::workspace_views::assets::{badge_pill, kind_icon, kind_label};
use crate::ui::workspace_views::*;

fn sync_viewport_size(store: &mut crate::state::DesktopStore, bounds: Bounds<Pixels>) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w > 40.0 && h > 40.0 {
        store.assets.graph_viewport_size = (w, h);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_graph_node_context_menu(
    app_state: &Entity<AppState>,
    node_id: String,
    node_title: String,
    has_path_source: bool,
    is_path_source: bool,
    locale: Locale,
) -> ContextMenuBuilder {
    let st_pin = app_state.clone();
    let id_pin = node_id.clone();
    let mut menu = ContextMenuBuilder::new("asset-graph-node-menu").item(
        "graph-ctx-pin-src",
        tr(locale, "Set as path source", "设为路径起点"),
        Some(LucideIcon::GitFork),
        move |_, cx| {
            let id = id_pin.clone();
            st_pin.update(cx, |s, cx| {
                s.store.set_assets_path_source(Some(id));
                cx.notify();
            });
        },
    );

    if has_path_source && !is_path_source {
        let st_trace = app_state.clone();
        let id_trace = node_id.clone();
        menu = menu.item(
            "graph-ctx-trace-here",
            tr(locale, "Trace shortest path here", "追踪到此节点最短路径"),
            Some(LucideIcon::ArrowRight),
            move |_, cx| {
                let id = id_trace.clone();
                st_trace.update(cx, |s, cx| {
                    s.store.select_asset(Some(id));
                    s.store.recompute_assets_path();
                    cx.notify();
                });
            },
        );
    }

    let st_focus = app_state.clone();
    let id_focus = node_id.clone();
    let st_link = app_state.clone();
    let id_link = node_id.clone();
    let st_ref = app_state.clone();
    let id_ref = node_id.clone();
    let st_edit = app_state.clone();
    let id_edit = node_id.clone();
    let st_del = app_state.clone();
    let id_del = node_id;

    menu.item(
        "graph-ctx-focus-subgraph",
        tr(locale, "Focus subgraph (1-6 hops)", "聚焦此节点关联子图"),
        Some(LucideIcon::Layers),
        move |_, cx| {
            let id = id_focus.clone();
            st_focus.update(cx, |s, cx| {
                let sc = s.store.assets.scope;
                s.store.set_assets_focus_root(sc, id);
                cx.notify();
            });
        },
    )
    .item(
        "graph-ctx-link-from",
        tr(locale, "Add outgoing link…", "从此节点创建关联…"),
        Some(LucideIcon::Plus),
        move |_, cx| {
            let id = id_link.clone();
            st_link.update(cx, |s, cx| {
                s.store.select_asset(Some(id.clone()));
                s.store.assets.link_draft_open = true;
                s.store.assets.link_draft_src_id = Some(id);
                cx.notify();
            });
        },
    )
    .item(
        "graph-ctx-ref-chat",
        tr(locale, "Reference in chat", "引用到对话"),
        Some(LucideIcon::MessageSquare),
        move |_, cx| {
            let id = id_ref.clone();
            st_ref.update(cx, |s, cx| {
                s.store.select_asset(Some(id));
                if let Some(detail) = s.store.assets.selected_detail.clone() {
                    let local_path = s.store.selected_asset_local_path();
                    s.store
                        .add_composer_asset_chip(&detail.asset, local_path.as_deref());
                    s.store.close_assets_explorer();
                    let loc = s.store.active_locale();
                    s.store.push_toast(
                        ToastLevel::Success,
                        tr(loc, "Attached asset reference to composer", "已将资产引用添加到输入框"),
                        Some(detail.asset.title),
                    );
                }
                cx.notify();
            });
        },
    )
    .item(
        "graph-ctx-edit",
        tr(locale, "Edit / Rename…", "编辑 / 重命名…"),
        Some(LucideIcon::Pencil),
        move |_, cx| {
            let id = id_edit.clone();
            st_edit.update(cx, |s, cx| {
                s.store.start_editing_asset(&id);
                cx.notify();
            });
        },
    )
    .separator()
    .danger_item(
        "graph-ctx-delete",
        tr(locale, "Delete asset", "删除资产"),
        Some(LucideIcon::Trash),
        move |_, cx| {
            let id = id_del.clone();
            let title = node_title.clone();
            st_del.update(cx, |s, cx| {
                let scope = s.store.assets.scope;
                let record = s
                    .store
                    .assets
                    .items
                    .iter()
                    .find(|i| i.id == id)
                    .cloned()
                    .or_else(|| {
                        s.store
                            .assets
                            .selected_detail
                            .as_ref()
                            .filter(|d| d.asset.id == id)
                            .map(|d| d.asset.clone())
                    })
                    .or_else(|| {
                        s.store
                            .resolved_asset_dir(scope)
                            .and_then(|dir| qioqio_assets::AssetStore::open(&dir, scope).ok())
                            .and_then(|st| st.get(&id).ok())
                    });
                s.store.delete_confirm_modal = Some(match record {
                    Some(rec) => DeleteConfirmTarget::for_asset(&rec),
                    None => DeleteConfirmTarget::Asset {
                        id,
                        title,
                        scope,
                        storage_mode: qioqio_assets::StorageMode::Inline,
                        external_path: None,
                        delete_source_file: false,
                    },
                });
                cx.notify();
            });
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_topology_canvas(
    app_state: &Entity<AppState>,
    graph: &AssetGraphResult,
    path_node_ids: &HashSet<String>,
    path_edge_ids: &HashSet<String>,
    path_dst_id: Option<&str>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let viewport_bounds_state = window.use_keyed_state("assets-graph-viewport-bounds", cx, |_, _| {
        Rc::new(Cell::new(Bounds::<Pixels>::default()))
    });
    let viewport_bounds_cell = viewport_bounds_state.read(cx).clone();

    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let selected_id = assets_state.selected_asset_id.clone();
    let selected_link_id = assets_state.graph_selected_link_id.clone();
    let path_source_id = assets_state.path_source_id.clone();
    let pan = assets_state.graph_pan;
    let zoom = assets_state.graph_zoom.clamp(0.45, 1.85);
    let state_filter = assets_state.graph_state_filter;
    let rel_filter = assets_state.graph_rel_filter.clone();
    let rel_bar_open = assets_state.graph_rel_bar_open || rel_filter.is_some();
    let has_search = !assets_state.search_query.trim().is_empty();
    let search_matched_ids: HashSet<String> = if has_search {
        assets_state.items.iter().map(|r| r.id.clone()).collect()
    } else {
        HashSet::new()
    };

    let focus_anchor = assets_state.graph_hovered_node.clone();
    let neighborhood: HashSet<String> = focus_anchor
        .as_deref()
        .map(|a| assets_state.connected_neighborhood(a))
        .unwrap_or_default();
    let has_hover_focus = focus_anchor.is_some();
    let has_active_path = !path_edge_ids.is_empty();

    let all_rels: Vec<String> = graph
        .edges
        .iter()
        .map(|e| e.rel.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let visible_edges: Vec<AssetLink> = graph
        .edges
        .iter()
        .filter(|e| {
            if let Some(st) = state_filter
                && e.state != st
            {
                return false;
            }
            if let Some(rf) = rel_filter.as_deref()
                && e.rel != rf
            {
                return false;
            }
            true
        })
        .cloned()
        .collect();

    let (positions, layer_bands) =
        compute_layered_positions(&graph.nodes, &assets_state.graph_node_offsets);

    let mut pair_totals: HashMap<(String, String), usize> = HashMap::new();
    for e in &visible_edges {
        let key = if e.src_id <= e.dst_id {
            (e.src_id.clone(), e.dst_id.clone())
        } else {
            (e.dst_id.clone(), e.src_id.clone())
        };
        *pair_totals.entry(key).or_insert(0) += 1;
    }
    let mut pair_seen: HashMap<(String, String), usize> = HashMap::new();

    struct EdgeLabelItem {
        edge: AssetLink,
        mid_world: (f32, f32),
        on_path: bool,
        is_selected: bool,
        dimmed: bool,
    }

    let mut paint_edges: Vec<PaintEdgeSpec> = Vec::with_capacity(visible_edges.len());
    let mut edge_labels: Vec<EdgeLabelItem> = Vec::with_capacity(visible_edges.len());
    for e in &visible_edges {
        let Some(&src_pos) = positions.get(&e.src_id) else {
            continue;
        };
        let Some(&dst_pos) = positions.get(&e.dst_id) else {
            continue;
        };
        let key = if e.src_id <= e.dst_id {
            (e.src_id.clone(), e.dst_id.clone())
        } else {
            (e.dst_id.clone(), e.src_id.clone())
        };
        let total = pair_totals.get(&key).copied().unwrap_or(1);
        let idx_slot = {
            let c = pair_seen.entry(key).or_insert(0);
            let cur = *c;
            *c += 1;
            cur
        };

        let (from, to, ctrl1, ctrl2) = compute_edge_geometry(src_pos, dst_pos, idx_slot, total);
        let on_path = path_edge_ids.contains(&e.id);
        let is_selected = selected_link_id.as_deref() == Some(e.id.as_str());
        let in_hover = has_hover_focus
            && neighborhood.contains(&e.src_id)
            && neighborhood.contains(&e.dst_id);
        let highlighted = on_path || is_selected || in_hover;
        let dimmed = if has_hover_focus {
            !in_hover && !on_path && !is_selected
        } else if has_active_path {
            !on_path && !is_selected
        } else if has_search {
            !search_matched_ids.contains(&e.src_id) && !search_matched_ids.contains(&e.dst_id)
        } else {
            false
        };

        let mid_world = cubic_bezier_eval(from, ctrl1, ctrl2, to, 0.5);
        edge_labels.push(EdgeLabelItem {
            edge: e.clone(),
            mid_world,
            on_path,
            is_selected,
            dimmed,
        });
        paint_edges.push(PaintEdgeSpec {
            from,
            to,
            ctrl1,
            ctrl2,
            state: e.state,
            on_path,
            selected: is_selected,
            highlighted,
            dimmed,
        });
    }

    let mut state_filters: Vec<(LinkState, &'static str, usize)> = vec![
        (LinkState::Verified, "assets-graph-state-verified", graph.summary.verified),
        (LinkState::Discovered, "assets-graph-state-discovered", graph.summary.discovered),
        (LinkState::Untested, "assets-graph-state-untested", graph.summary.untested),
        (LinkState::Failed, "assets-graph-state-failed", graph.summary.failed),
    ];
    if graph.summary.obsolete > 0 {
        state_filters.push((
            LinkState::Obsolete,
            "assets-graph-state-obsolete",
            graph.summary.obsolete,
        ));
    }

    let st_state_all = app_state.clone();
    let st_rel_toggle = app_state.clone();
    let st_rel_all = app_state.clone();
    let st_zoom_out = app_state.clone();
    let st_zoom_in = app_state.clone();
    let st_fit_layout = app_state.clone();
    let st_reset_layout = app_state.clone();
    let st_prepaint = app_state.clone();

    let st_bg_down = app_state.clone();
    let st_move = app_state.clone();
    let st_up = app_state.clone();
    let st_wheel = app_state.clone();

    let bounds_for_prepaint = viewport_bounds_cell.clone();
    let bounds_for_bg_down = viewport_bounds_cell.clone();
    let bounds_for_wheel = viewport_bounds_cell.clone();
    let bounds_for_zoom_out = viewport_bounds_cell.clone();
    let bounds_for_zoom_in = viewport_bounds_cell.clone();
    let bounds_for_fit = viewport_bounds_cell;

    let bands_for_paint = layer_bands.clone();
    let bands_for_labels = layer_bands;
    let show_gesture_hint = assets_state.graph_viewport_size.0 >= 540.0;
    let compact_nodes = zoom < 0.60;
    let tight_nodes = !compact_nodes && zoom < 0.82;

    v_flex()
        .id("assets-graph-topology")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .h_full()
        .gap_1p5()
        // Compact 1-row state filter strip + collapsible relation filter toggle
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .overflow_hidden()
                                .child(
                                    action_button(
                                        "assets-graph-state-all",
                                        format!(
                                            "{} ({})",
                                            tr(locale, "All", "全部"),
                                            graph.edges.len()
                                        ),
                                        if state_filter.is_none() {
                                            ControlTone::Primary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_state_all.update(cx, |s, cx| {
                                            s.store.set_assets_graph_state_filter(None);
                                            cx.notify();
                                        });
                                    }),
                                )
                                .children(state_filters.into_iter().map(|(st_val, btn_id, count)| {
                                    let active = state_filter == Some(st_val);
                                    let st_c = app_state.clone();
                                    let label = if count > 0 {
                                        format!("{} ({count})", link_state_label(st_val, locale))
                                    } else {
                                        link_state_label(st_val, locale).to_owned()
                                    };
                                    action_button(
                                        btn_id,
                                        label,
                                        if active {
                                            ControlTone::Primary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_c.update(cx, |s, cx| {
                                            let next = if s.store.assets.graph_state_filter
                                                == Some(st_val)
                                            {
                                                None
                                            } else {
                                                Some(st_val)
                                            };
                                            s.store.set_assets_graph_state_filter(next);
                                            cx.notify();
                                        });
                                    })
                                })),
                        )
                        .when(!all_rels.is_empty(), |row| {
                            let rel_btn_label = match rel_filter.as_deref() {
                                Some(rf) => format!("{}: {rf}", tr(locale, "Rel", "关系")),
                                None => format!(
                                    "{} ({})",
                                    tr(locale, "Rels", "关系"),
                                    all_rels.len()
                                ),
                            };
                            row.child(
                                action_button(
                                    "assets-graph-rel-toggle",
                                    rel_btn_label,
                                    if rel_filter.is_some() || rel_bar_open {
                                        ControlTone::Secondary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(if rel_bar_open {
                                    LucideIcon::ChevronUp
                                } else {
                                    LucideIcon::ChevronDown
                                }))
                                .on_click(move |_, _, cx| {
                                    st_rel_toggle.update(cx, |s, cx| {
                                        s.store.assets.graph_rel_bar_open =
                                            !s.store.assets.graph_rel_bar_open;
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                .when(rel_bar_open && !all_rels.is_empty(), |col| {
                    col.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                action_button(
                                    "assets-graph-rel-all",
                                    tr(locale, "All Rels", "全部关系"),
                                    if rel_filter.is_none() {
                                        ControlTone::Secondary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_rel_all.update(cx, |s, cx| {
                                        s.store.set_assets_graph_rel_filter(None);
                                        cx.notify();
                                    });
                                }),
                            )
                            .children(all_rels.iter().map(|rel| {
                                let active = rel_filter.as_deref() == Some(rel.as_str());
                                let rel_click = rel.clone();
                                let st_r = app_state.clone();
                                action_button(
                                    ElementId::Name(format!("assets-graph-rel-{rel}").into()),
                                    rel.clone(),
                                    if active {
                                        ControlTone::Secondary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let next_rel = rel_click.clone();
                                    st_r.update(cx, |s, cx| {
                                        let next = if s.store.assets.graph_rel_filter.as_deref()
                                            == Some(next_rel.as_str())
                                        {
                                            None
                                        } else {
                                            Some(next_rel)
                                        };
                                        s.store.set_assets_graph_rel_filter(next);
                                        cx.notify();
                                    });
                                })
                            })),
                    )
                }),
        )
        // Interactive Full-Bleed 2D Vector GPUI Canvas Viewport
        .child(
            div()
                .id("assets-graph-canvas-viewport")
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h(px(180.0))
                .overflow_hidden()
                .rounded_xl()
                .bg(pal.bg_sidebar)
                .border_1()
                .border_color(pal.border_subtle)
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                    let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                    let click_count = ev.click_count;
                    let b = bounds_for_bg_down.get();
                    st_bg_down.update(cx, |s, cx| {
                        if click_count >= 2 {
                            sync_viewport_size(&mut s.store, b);
                            s.store.assets.fit_graph_layout();
                        } else {
                            let orig = s.store.assets.graph_pan;
                            s.store.assets.graph_selected_link_id = None;
                            s.store.assets.graph_drag = GraphDragState::Pan {
                                start_mouse: pos,
                                orig_pan: orig,
                            };
                        }
                        cx.notify();
                    });
                })
                .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                    let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                    let left_held = ev.pressed_button == Some(MouseButton::Left);
                    st_move.update(cx, |s, cx| {
                        if !left_held {
                            if !matches!(s.store.assets.graph_drag, GraphDragState::Idle) {
                                s.store.assets.graph_drag = GraphDragState::Idle;
                                cx.notify();
                            }
                            return;
                        }
                        let zoom_now = s.store.assets.graph_zoom.clamp(0.45, 1.85);
                        match &mut s.store.assets.graph_drag {
                            GraphDragState::Idle => {}
                            GraphDragState::Pan {
                                start_mouse,
                                orig_pan,
                            } => {
                                s.store.assets.graph_user_transformed = true;
                                s.store.assets.graph_pan = (
                                    orig_pan.0 + (pos.0 - start_mouse.0),
                                    orig_pan.1 + (pos.1 - start_mouse.1),
                                );
                                cx.notify();
                            }
                            GraphDragState::Node {
                                node_id,
                                start_mouse,
                                orig_offset,
                                moved,
                            } => {
                                let dx_px = pos.0 - start_mouse.0;
                                let dy_px = pos.1 - start_mouse.1;
                                if dx_px.hypot(dy_px) >= 4.0 {
                                    *moved = true;
                                }
                                let nid = node_id.clone();
                                let next_off = (
                                    orig_offset.0 + dx_px / zoom_now,
                                    orig_offset.1 + dy_px / zoom_now,
                                );
                                s.store.assets.graph_node_offsets.insert(nid, next_off);
                                cx.notify();
                            }
                        }
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                    st_up.update(cx, |s, cx| {
                        let prev = std::mem::take(&mut s.store.assets.graph_drag);
                        if let GraphDragState::Node { node_id, moved, .. } = prev
                            && !moved
                        {
                            s.store.select_asset(Some(node_id));
                        }
                        cx.notify();
                    });
                })
                .on_scroll(move |ev: &ScrollEvent, _, cx| {
                    let dy = f32::from(ev.delta.pixel_delta(px(24.0)).y);
                    if dy.abs() < 0.1 {
                        return;
                    }
                    let factor = if dy > 0.0 { 1.08 } else { 0.92 };
                    let b = bounds_for_wheel.get();
                    let anchor = if f32::from(b.size.width) > 40.0 {
                        (
                            f32::from(ev.position.x - b.origin.x),
                            f32::from(ev.position.y - b.origin.y),
                        )
                    } else {
                        (380.0, 230.0)
                    };
                    st_wheel.update(cx, |s, cx| {
                        sync_viewport_size(&mut s.store, b);
                        s.store.assets.zoom_graph_at(factor, anchor);
                        cx.notify();
                    });
                })
                // Layer 0: GPU Vector Canvas (dot grid + layer bands + cubic Bezier edges + arrowheads)
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            bounds_for_prepaint.set(bounds);
                            let bw = f32::from(bounds.size.width);
                            let bh = f32::from(bounds.size.height);
                            if bw > 80.0 && bh > 80.0 {
                                let (needs_sync, should_refit) = {
                                    let a = &st_prepaint.read(cx).store.assets;
                                    let size_changed = (a.graph_viewport_size.0 - bw).abs() > 2.0
                                        || (a.graph_viewport_size.1 - bh).abs() > 2.0;
                                    let major_resize = (a.graph_viewport_size.0 - bw).abs() > 16.0
                                        || (a.graph_viewport_size.1 - bh).abs() > 16.0;
                                    let refit = a.graph_auto_fit_pending
                                        || (major_resize
                                            && !a.graph_user_transformed
                                            && matches!(a.graph_drag, GraphDragState::Idle));
                                    (a.graph_auto_fit_pending || size_changed, refit)
                                };
                                if needs_sync {
                                    let st_defer = st_prepaint.clone();
                                    window.defer(cx, move |_window, cx| {
                                        st_defer.update(cx, |s, cx| {
                                            s.store.assets.graph_viewport_size = (bw, bh);
                                            if should_refit || s.store.assets.graph_auto_fit_pending
                                            {
                                                s.store.assets.graph_auto_fit_pending = false;
                                                s.store.assets.fit_graph_layout();
                                                cx.notify();
                                            }
                                        });
                                    });
                                }
                            }
                        },
                        move |bounds: Bounds<Pixels>, (), window, _| {
                            let ox = f32::from(bounds.origin.x);
                            let oy = f32::from(bounds.origin.y);
                            let bw = f32::from(bounds.size.width);
                            let bh = f32::from(bounds.size.height);

                            // 1. Pan/Zoom dot grid
                            let step = (24.0 * zoom).max(12.0);
                            let start_x = pan.0.rem_euclid(step);
                            let start_y = pan.1.rem_euclid(step);
                            let dot_color = pal.border.opacity(0.42);
                            let mut gy = start_y;
                            while gy < bh {
                                let mut gx = start_x;
                                while gx < bw {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(ox + gx), px(oy + gy)),
                                            size(px(1.5), px(1.5)),
                                        ),
                                        dot_color,
                                    ));
                                    gx += step;
                                }
                                gy += step;
                            }

                            // 2. High-contrast topological layer column bands
                            for band in &bands_for_paint {
                                let tl = world_to_screen((band.x, band.y), pan, zoom);
                                let br = world_to_screen(
                                    (band.x + band.w, band.y + band.h),
                                    pan,
                                    zoom,
                                );
                                let rect_bounds = Bounds::new(
                                    point(px(ox + tl.0), px(oy + tl.1)),
                                    Size {
                                        width: px((br.0 - tl.0).max(1.0)),
                                        height: px((br.1 - tl.1).max(1.0)),
                                    },
                                );
                                window.paint_quad(
                                    fill(rect_bounds, pal.bg_surface.opacity(0.68))
                                        .corner_radii(px(10.0)),
                                );
                                let mut border = PathBuilder::stroke(px(1.0))
                                    .dash_array(&[px(5.0), px(4.0)]);
                                let x0 = ox + tl.0;
                                let y0 = oy + tl.1;
                                let x1 = ox + br.0;
                                let y1 = oy + br.1;
                                border.move_to(point(px(x0), px(y0)));
                                border.line_to(point(px(x1), px(y0)));
                                border.line_to(point(px(x1), px(y1)));
                                border.line_to(point(px(x0), px(y1)));
                                border.line_to(point(px(x0), px(y0)));
                                if let Ok(path) = border.build() {
                                    window.paint_path(path, pal.border.opacity(0.58));
                                }
                            }

                            // 3. Smooth cubic Bezier directed edges + tangent-aligned arrowheads
                            let mut ordered: Vec<&PaintEdgeSpec> = paint_edges.iter().collect();
                            ordered.sort_by_key(|e| {
                                if e.on_path {
                                    3u8
                                } else if e.selected {
                                    2u8
                                } else if e.highlighted {
                                    1u8
                                } else {
                                    0u8
                                }
                            });

                            for e in ordered {
                                let s0 = world_to_screen(e.from, pan, zoom);
                                let s1 = world_to_screen(e.to, pan, zoom);
                                let c1 = world_to_screen(e.ctrl1, pan, zoom);
                                let c2 = world_to_screen(e.ctrl2, pan, zoom);
                                let p0 = point(px(ox + s0.0), px(oy + s0.1));
                                let p1 = point(px(ox + s1.0), px(oy + s1.1));
                                let pc1 = point(px(ox + c1.0), px(oy + c1.1));
                                let pc2 = point(px(ox + c2.0), px(oy + c2.1));

                                let color = edge_stroke_color(e, &pal);
                                let dashed = matches!(
                                    e.state,
                                    LinkState::Untested | LinkState::Failed | LinkState::Obsolete
                                ) && !e.on_path;

                                // Outer vector glow for shortest-path or selected edges
                                if e.on_path || e.selected {
                                    let mut glow =
                                        PathBuilder::stroke(px(6.5 * zoom.clamp(0.7, 1.3)));
                                    glow.move_to(p0);
                                    glow.cubic_bezier_to(p1, pc1, pc2);
                                    if let Ok(path) = glow.build() {
                                        let glow_col = if e.on_path {
                                            pal.success.opacity(0.24)
                                        } else {
                                            pal.accent.opacity(0.24)
                                        };
                                        window.paint_path(path, glow_col);
                                    }
                                }

                                let stroke_w = if e.on_path || e.selected {
                                    2.8
                                } else if e.highlighted {
                                    2.3
                                } else {
                                    1.75
                                };
                                let mut pb = PathBuilder::stroke(px(stroke_w));
                                if dashed {
                                    pb = pb.dash_array(&[px(6.0), px(4.0)]);
                                }
                                pb.move_to(p0);
                                pb.cubic_bezier_to(p1, pc1, pc2);
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, color);
                                }

                                // Tangent-aligned filled arrowhead at `p1` (along `p1 - pc2`).
                                let mut tx = s1.0 - c2.0;
                                let mut ty = s1.1 - c2.1;
                                let tlen = tx.hypot(ty);
                                if tlen > 0.001 {
                                    tx /= tlen;
                                    ty /= tlen;
                                } else {
                                    tx = 1.0;
                                    ty = 0.0;
                                }
                                let nx = -ty;
                                let ny = tx;
                                let ah = if e.on_path || e.selected { 8.0 } else { 6.5 }
                                    * zoom.clamp(0.7, 1.3);
                                let tip_x = ox + s1.0;
                                let tip_y = oy + s1.1;
                                let back_x = tip_x - tx * ah * 1.45;
                                let back_y = tip_y - ty * ah * 1.45;
                                let wing = ah * 0.72;

                                let mut arrow = PathBuilder::fill();
                                arrow.move_to(point(px(tip_x), px(tip_y)));
                                arrow.line_to(point(
                                    px(back_x + nx * wing),
                                    px(back_y + ny * wing),
                                ));
                                arrow.line_to(point(
                                    px(back_x - nx * wing),
                                    px(back_y - ny * wing),
                                ));
                                arrow.line_to(point(px(tip_x), px(tip_y)));
                                if let Ok(path) = arrow.build() {
                                    window.paint_path(path, color);
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                // Layer 1a: Layer depth headers (`L0 · 1`, `L1 · 2`, ...)
                .children(bands_for_labels.into_iter().map(|band| {
                    let pos = world_to_screen((band.x + 8.0, band.y + 4.0), pan, zoom);
                    div()
                        .absolute()
                        .left(px(pos.0))
                        .top(px(pos.1))
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_secondary)
                        .child(format!(
                            "{} L{} · {}",
                            tr(locale, "Layer", "层级"),
                            band.depth,
                            band.count
                        ))
                }))
                // Layer 1b: Interactive draggable native GPUI asset node cards
                .children(graph.nodes.iter().filter_map(|node| {
                    let world = *positions.get(&node.id)?;
                    let scr = world_to_screen(world, pan, zoom);
                    let is_sel = selected_id.as_deref() == Some(node.id.as_str());
                    let is_src = path_source_id.as_deref() == Some(node.id.as_str());
                    let is_dst = path_dst_id == Some(node.id.as_str());
                    let on_path = path_node_ids.contains(&node.id);
                    let in_hover = !has_hover_focus || neighborhood.contains(&node.id);
                    let search_hit = has_search && search_matched_ids.contains(&node.id);
                    let dimmed = if has_hover_focus {
                        !in_hover && !on_path
                    } else if has_active_path {
                        !on_path
                    } else if has_search {
                        !search_hit
                    } else {
                        false
                    };

                    let border_col = if is_sel || is_src || search_hit {
                        pal.accent
                    } else if on_path {
                        pal.success
                    } else {
                        pal.border
                    };
                    let bg_col = if is_sel {
                        pal.bg_row_active
                    } else if on_path {
                        pal.success_soft
                    } else if search_hit {
                        pal.accent_soft
                    } else {
                        pal.bg_surface
                    };

                    let nid_down = node.id.clone();
                    let nid_hover = node.id.clone();
                    let nid_ctx = node.id.clone();
                    let title_ctx = node.title.clone();
                    let st_down = app_state.clone();
                    let st_hover = app_state.clone();
                    let st_ctx = app_state.clone();
                    let has_ps = path_source_id.is_some();

                    Some(
                        v_flex()
                            .id(ElementId::Name(format!("asset-graph-node-{}", node.id).into()))
                            .absolute()
                            .left(px(scr.0))
                            .top(px(scr.1))
                            .w(px(NODE_W * zoom))
                            .h(px(NODE_H * zoom))
                            .overflow_hidden()
                            .when(compact_nodes, |c| c.px_1p5().py_1().justify_center())
                            .when(tight_nodes, |c| c.px_2().py_1().justify_between().gap_0p5())
                            .when(!compact_nodes && !tight_nodes, |c| {
                                c.px_2p5().py_2().justify_between().gap_1()
                            })
                            .cursor_grab()
                            .rounded_lg()
                            .bg(bg_col)
                            .when(search_hit || is_sel, gpui_kit::Styled::border_2)
                            .when(!search_hit && !is_sel, gpui_kit::Styled::border_1)
                            .border_color(border_col)
                            .when(dimmed, |card| card.opacity(0.32))
                            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                                let id = nid_down.clone();
                                st_down.update(cx, |s, cx| {
                                    let orig = s
                                        .store
                                        .assets
                                        .graph_node_offsets
                                        .get(&id)
                                        .copied()
                                        .unwrap_or((0.0, 0.0));
                                    s.store.assets.graph_drag = GraphDragState::Node {
                                        node_id: id,
                                        start_mouse: pos,
                                        orig_offset: orig,
                                        moved: false,
                                    };
                                    cx.notify();
                                });
                            })
                            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                cx.stop_propagation();
                                let menu = build_graph_node_context_menu(
                                    &st_ctx,
                                    nid_ctx.clone(),
                                    title_ctx.clone(),
                                    has_ps,
                                    is_src,
                                    locale,
                                );
                                open_context_menu(&st_ctx, ev.position, menu, window, cx);
                            })
                            .on_hover(move |hovered, _, cx| {
                                let id = nid_hover.clone();
                                st_hover.update(cx, |s, cx| {
                                    if *hovered {
                                        s.store.assets.graph_hovered_node = Some(id);
                                    } else if s.store.assets.graph_hovered_node.as_deref()
                                        == Some(id.as_str())
                                    {
                                        s.store.assets.graph_hovered_node = None;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Icon::new(kind_icon(node.kind))
                                                    .size(pal.icon(if compact_nodes { 11.5 } else { 13.0 }))
                                                    .text_color(if is_sel || is_src || search_hit {
                                                        pal.accent
                                                    } else if on_path {
                                                        pal.success
                                                    } else {
                                                        pal.text_secondary
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(if compact_nodes {
                                                        pal.fonts.micro
                                                    } else {
                                                        pal.fonts.xs
                                                    })
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_primary)
                                                    .truncate()
                                                    .child(node.title.clone()),
                                            ),
                                    )
                                    .when(node.sensitivity == Sensitivity::Secret, |row| {
                                        row.child(
                                            Icon::new(LucideIcon::Lock)
                                                .size(pal.icon(10.5))
                                                .text_color(pal.danger),
                                        )
                                    })
                                    .when(compact_nodes && (is_src || is_dst), |row| {
                                        row.child(badge_pill(
                                            if is_src {
                                                tr(locale, "SRC", "起")
                                            } else {
                                                tr(locale, "DST", "终")
                                            },
                                            if is_src { pal.accent } else { pal.success },
                                            if is_src { pal.accent_soft } else { pal.success_soft },
                                            &pal,
                                        ))
                                    }),
                            )
                            .when(!compact_nodes, |card| {
                                card.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .truncate()
                                                .child(if is_src || is_dst {
                                                    format!("L{}", node.depth)
                                                } else {
                                                    format!(
                                                        "L{} · {}",
                                                        node.depth,
                                                        kind_label(node.kind, locale)
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1()
                                                .when(is_src, |r| {
                                                    r.child(badge_pill(
                                                        tr(locale, "SRC", "起点"),
                                                        pal.accent,
                                                        pal.accent_soft,
                                                        &pal,
                                                    ))
                                                })
                                                .when(is_dst, |r| {
                                                    r.child(badge_pill(
                                                        tr(locale, "DST", "终点"),
                                                        pal.success,
                                                        pal.success_soft,
                                                        &pal,
                                                    ))
                                                })
                                                .child(badge_pill(
                                                    &format!(
                                                        "{}→{}",
                                                        node.in_degree, node.out_degree
                                                    ),
                                                    pal.text_secondary,
                                                    pal.bg_canvas,
                                                    &pal,
                                                )),
                                        ),
                                )
                            })
                            .test_support(),
                    )
                }))
                // Layer 1c: Collision-deconflicted opaque-backed edge midpoint pills (above curves & nodes)
                .children({
                    let mut ordered_labels = edge_labels;
                    ordered_labels.sort_by_key(|item| {
                        let prio = if item.is_selected {
                            0u8
                        } else if item.on_path {
                            1u8
                        } else if !item.dimmed {
                            2u8
                        } else {
                            3u8
                        };
                        (prio, item.edge.id.clone())
                    });
                    let mut placed: Vec<(f32, f32, f32)> = Vec::with_capacity(ordered_labels.len());
                    ordered_labels
                        .into_iter()
                        .map(
                            move |EdgeLabelItem {
                                      edge,
                                      mid_world,
                                      on_path,
                                      is_selected,
                                      dimmed,
                                  }| {
                                let base_scr = world_to_screen(mid_world, pan, zoom);
                                let (fg, bg) = link_state_colors(edge.state, &pal);
                                let edge_id_click = edge.id.clone();
                                let st_edge = app_state.clone();
                                let text = edge.rel.clone();
                                let est_w =
                                    (text.chars().count() as f32 * 6.6 + 24.0).clamp(48.0, 148.0);
                                let mut cy = base_scr.1;
                                let candidates = [0.0_f32, -22.0, 22.0, -44.0, 44.0, -66.0, 66.0];
                                for dy in candidates {
                                    let try_y = base_scr.1 + dy;
                                    let collides = placed.iter().any(|(px_c, py_c, pw)| {
                                        (base_scr.0 - *px_c).abs() < (est_w + *pw) * 0.5 + 6.0
                                            && (try_y - *py_c).abs() < 21.0
                                    });
                                    if !collides {
                                        cy = try_y;
                                        break;
                                    }
                                }
                                placed.push((base_scr.0, cy, est_w));

                                let pill_fg = if on_path {
                                    pal.success
                                } else if is_selected {
                                    pal.accent
                                } else {
                                    fg
                                };
                                let pill_bg = if on_path {
                                    pal.success_soft
                                } else if is_selected {
                                    pal.accent_soft
                                } else {
                                    bg
                                };

                                div()
                                    .id(ElementId::Name(
                                        format!("asset-canvas-edge-{}", edge.id).into(),
                                    ))
                                    .absolute()
                                    .left(px(base_scr.0 - est_w * 0.5))
                                    .top(px(cy - 10.0))
                                    .rounded_sm()
                                    .bg(pal.bg_surface)
                                    .when(dimmed, |lbl| lbl.opacity(0.45))
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        let id = edge_id_click.clone();
                                        st_edge.update(cx, |s, cx| {
                                            s.store.assets.graph_selected_link_id =
                                                if s.store.assets.graph_selected_link_id.as_deref()
                                                    == Some(id.as_str())
                                                {
                                                    None
                                                } else {
                                                    Some(id)
                                                };
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .py(px(1.5))
                                            .rounded_sm()
                                            .bg(pill_bg)
                                            .border_1()
                                            .border_color(if on_path || is_selected {
                                                pill_fg
                                            } else {
                                                pill_fg.opacity(0.55)
                                            })
                                            .child(
                                                div()
                                                    .w(px(5.0))
                                                    .h(px(5.0))
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(pill_fg),
                                            )
                                            .child(
                                                div()
                                                    .font_family(pal.mono_font_family)
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pill_fg)
                                                    .whitespace_nowrap()
                                                    .child(text),
                                            ),
                                    )
                                    .test_support()
                            },
                        )
                        .collect::<Vec<_>>()
                })
                // Layer 2: Floating Canvas Controls HUD (bottom-left gesture hint + bottom-right zoom/fit/reset)
                .when(show_gesture_hint, |vp| {
                    vp.child(
                        div()
                            .absolute()
                            .left(px(10.0))
                            .bottom(px(10.0))
                            .px_2()
                            .py(px(3.0))
                            .rounded_md()
                            .bg(pal.bg_surface.opacity(0.88))
                            .border_1()
                            .border_color(pal.border_subtle)
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(tr(
                                locale,
                                "Drag · Pan · Scroll zoom · Double-click fit",
                                "拖拽节点 · 平移 · 滚轮缩放 · 双击适配",
                            )),
                    )
                })
                .child(
                    h_flex()
                        .id("assets-graph-hud")
                        .absolute()
                        .right(px(10.0))
                        .bottom(px(10.0))
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(3.0))
                        .rounded_lg()
                        .bg(pal.bg_surface.opacity(0.95))
                        .border_1()
                        .border_color(pal.border)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            action_button(
                                "assets-graph-zoom-out",
                                "−",
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let b = bounds_for_zoom_out.get();
                                st_zoom_out.update(cx, |s, cx| {
                                    sync_viewport_size(&mut s.store, b);
                                    s.store.assets.zoom_graph_center(-0.15);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            div()
                                .id("assets-graph-zoom-label")
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child(format!("{}%", (zoom * 100.0).round() as i32))
                                .test_support(),
                        )
                        .child(
                            action_button(
                                "assets-graph-zoom-in",
                                "+",
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let b = bounds_for_zoom_in.get();
                                st_zoom_in.update(cx, |s, cx| {
                                    sync_viewport_size(&mut s.store, b);
                                    s.store.assets.zoom_graph_center(0.15);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            div()
                                .h(px(12.0))
                                .w(px(1.0))
                                .mx(px(2.0))
                                .bg(pal.border_subtle),
                        )
                        .child(
                            action_button(
                                "assets-graph-fit-view",
                                tr(locale, "Fit", "适配"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let b = bounds_for_fit.get();
                                st_fit_layout.update(cx, |s, cx| {
                                    sync_viewport_size(&mut s.store, b);
                                    s.store.assets.fit_graph_layout();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "assets-graph-reset-layout",
                                tr(locale, "Reset", "重置"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_reset_layout.update(cx, |s, cx| {
                                    s.store.assets.reset_graph_layout();
                                    cx.notify();
                                });
                            }),
                        )
                        .test_support(),
                )
                .test_support(),
        )
        .test_support()
        .into_any_element()
}
