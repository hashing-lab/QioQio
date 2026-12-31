//! Tab 3 (`Relation Graph`): pure-Rust GPUI hybrid vector canvas + native interactive node cards.
//!
//! - Bottom layer: GPU `canvas()` drawing a pan/zoom dot grid, dashed `[AND:group_key]`
//!   hyperedge cluster frames, smooth cubic Bezier directed edges, and filled arrowheads.
//! - Top layer: native GPUI `div` fact cards supporting mouse-drag repositioning, background
//!   canvas panning, scroll-wheel zoom (`0.45x..=1.85x`), relation filters, and live
//!   upstream/downstream causal-chain highlighting.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gpui_kit::{
    Bounds, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels,
    ScrollEvent, Size, canvas, fill, point, px, size,
};
use qioqio_facts::{FactRecord, RelationEdge};

use super::super::*;
use crate::state::GraphDragState;

const NODE_W: f32 = 228.0;
const NODE_H: f32 = 68.0;
const COL_GAP: f32 = 112.0;
const ROW_GAP: f32 = 34.0;

fn compute_layered_positions(
    edges: &[RelationEdge],
    offsets: &HashMap<String, (f32, f32)>,
) -> (Vec<String>, HashMap<String, (f32, f32)>) {
    let mut node_set = BTreeSet::new();
    let mut in_deg: HashMap<String, usize> = HashMap::new();

    for e in edges {
        node_set.insert(e.from_id.clone());
        node_set.insert(e.to_id.clone());
        in_deg.entry(e.from_id.clone()).or_insert(0);
        *in_deg.entry(e.to_id.clone()).or_insert(0) += 1;
    }

    let nodes: Vec<String> = node_set.into_iter().collect();
    let mut layer: HashMap<String, usize> = HashMap::new();
    for n in &nodes {
        if in_deg.get(n).copied().unwrap_or(0) == 0 {
            layer.insert(n.clone(), 0);
        }
    }

    // Relax topological depth up to 6 hops (gracefully handles cycles)
    for _ in 0..6 {
        let mut changed = false;
        for e in edges {
            let src_l = layer.get(&e.from_id).copied().unwrap_or(0);
            let dst_l = layer.get(&e.to_id).copied().unwrap_or(0);
            let next_l = src_l + 1;
            if next_l > dst_l && next_l <= 5 {
                layer.insert(e.to_id.clone(), next_l);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut by_col: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for n in &nodes {
        let col = layer.get(n).copied().unwrap_or(0);
        by_col.entry(col).or_default().push(n.clone());
    }

    let mut positions = HashMap::new();
    for (col, col_nodes) in by_col {
        for (row, id) in col_nodes.into_iter().enumerate() {
            let base_x = 28.0 + col as f32 * (NODE_W + COL_GAP);
            let base_y = 28.0 + row as f32 * (NODE_H + ROW_GAP);
            let (dx, dy) = offsets.get(&id).copied().unwrap_or((0.0, 0.0));
            positions.insert(id, (base_x + dx, base_y + dy));
        }
    }
    (nodes, positions)
}

#[derive(Clone)]
struct PaintEdgeSpec {
    from: (f32, f32),
    to: (f32, f32),
    is_and: bool,
    highlighted: bool,
    dimmed: bool,
}

#[derive(Clone)]
struct PaintClusterSpec {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

fn world_to_screen(pt: (f32, f32), pan: (f32, f32), zoom: f32) -> (f32, f32) {
    (pt.0 * zoom + pan.0, pt.1 * zoom + pan.1)
}

pub(super) fn render_relation_graph_canvas(
    app_state: &Entity<AppState>,
    compact: bool,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let fc = &store.fact_cloud;

    let Some(snap) = fc.snapshot.as_ref() else {
        return div().into_any_element();
    };

    let all_edges = &snap.edges;
    let vault_edges: Vec<&RelationEdge> = all_edges
        .iter()
        .filter(|e| {
            fc.selected_vault
                .as_deref()
                .is_none_or(|v| e.vault == v)
        })
        .collect();
    let rel_filter = fc.graph_relation_filter.clone();
    let mut rel_kinds: Vec<String> = vault_edges
        .iter()
        .map(|e| e.relation_kind.as_str().to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    rel_kinds.sort();

    let visible_edges: Vec<RelationEdge> = vault_edges
        .iter()
        .filter(|e| {
            if let Some(rf) = rel_filter.as_deref()
                && e.relation_kind.as_str() != rf
            {
                return false;
            }
            true
        })
        .map(|e| (*e).clone())
        .collect();

    let pan = fc.graph_pan;
    let zoom = fc.graph_zoom.clamp(0.45, 1.85);
    let compact_nodes = zoom < 0.72;
    let tight_nodes = !compact_nodes && zoom < 0.90;
    let selected_id = fc.selected_fact_id.clone();
    let focus_anchor = fc
        .graph_hovered_node
        .clone()
        .or_else(|| selected_id.clone());
    let causal_nodes: HashSet<String> = focus_anchor
        .as_deref()
        .map(|a| fc.causal_chain_nodes(a))
        .unwrap_or_default();
    let has_focus = focus_anchor.is_some();

    let facts_by_id: HashMap<&str, &FactRecord> =
        snap.facts.iter().map(|f| (f.id.as_str(), f)).collect();
    let (node_ids, positions) = compute_layered_positions(&visible_edges, &fc.graph_node_offsets);

    // Compute AND-group bounding clusters in world space
    let mut and_groups: BTreeMap<String, Vec<(f32, f32)>> = BTreeMap::new();
    for e in &visible_edges {
        if let Some(gk) = e.group_key.as_deref().filter(|s| !s.is_empty()) {
            let entry = and_groups.entry(gk.to_owned()).or_default();
            if let Some(&p) = positions.get(&e.from_id) {
                entry.push(p);
            }
            if let Some(&p) = positions.get(&e.to_id) {
                entry.push(p);
            }
        }
    }
    let clusters: Vec<(String, PaintClusterSpec)> = and_groups
        .into_iter()
        .filter(|(_, pts)| pts.len() >= 2)
        .map(|(gk, pts)| {
            let mut min_x = f32::MAX;
            let mut min_y = f32::MAX;
            let mut max_x = f32::MIN;
            let mut max_y = f32::MIN;
            for (x, y) in pts {
                min_x = min_x.min(x - 14.0);
                min_y = min_y.min(y - 14.0);
                max_x = max_x.max(x + NODE_W + 14.0);
                max_y = max_y.max(y + NODE_H + 22.0);
            }
            (
                gk,
                PaintClusterSpec {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                },
            )
        })
        .collect();

    let paint_edges: Vec<PaintEdgeSpec> = visible_edges
        .iter()
        .filter_map(|e| {
            let a = *positions.get(&e.from_id)?;
            let b = *positions.get(&e.to_id)?;
            let in_chain = has_focus
                && causal_nodes.contains(&e.from_id)
                && causal_nodes.contains(&e.to_id);
            Some(PaintEdgeSpec {
                from: (a.0 + NODE_W, a.1 + NODE_H * 0.5),
                to: (b.0, b.1 + NODE_H * 0.5),
                is_and: e.group_key.as_deref().is_some_and(|g| !g.is_empty()),
                highlighted: in_chain,
                dimmed: has_focus && !in_chain,
            })
        })
        .collect();

    let paint_clusters: Vec<PaintClusterSpec> = clusters.iter().map(|(_, c)| c.clone()).collect();

    let (world_min, world_max) = if positions.is_empty() {
        ((0.0_f32, 0.0_f32), (NODE_W, NODE_H))
    } else {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for &(x, y) in positions.values() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + NODE_W);
            max_y = max_y.max(y + NODE_H);
        }
        ((min_x, min_y), (max_x, max_y))
    };

    let st_all_rel = app_state.clone();
    let st_zoom_out = app_state.clone();
    let st_zoom_in = app_state.clone();
    let st_fit = app_state.clone();
    let st_reset_layout = app_state.clone();
    let st_bg_down = app_state.clone();
    let st_move = app_state.clone();
    let st_up = app_state.clone();
    let st_up_out = app_state.clone();
    let st_wheel = app_state.clone();
    let st_prepaint = app_state.clone();

    v_flex()
        .id("fc-graph-root")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .when(compact, |el| el.p_2p5().gap_2())
        .when(!compact, |el| el.p_4().gap_2p5())
        // Graph Toolbar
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
                            action_button(
                                "fc-graph-rel-all",
                                format!(
                                    "{} ({})",
                                    tr(locale, "All edges", "全部关系"),
                                    vault_edges.len()
                                ),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(rel_filter.is_none())
                            .on_click(move |_, _, cx| {
                                st_all_rel.update(cx, |s, cx| {
                                    s.store.fact_cloud.graph_relation_filter = None;
                                    cx.notify();
                                });
                            }),
                        )
                        .children(rel_kinds.into_iter().map(|rk| {
                            let is_sel = rel_filter.as_deref() == Some(rk.as_str());
                            let st_r = app_state.clone();
                            let rk_click = rk.clone();
                            action_button(
                                ElementId::Name(format!("fc-graph-rel-{rk}").into()),
                                rk,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(is_sel)
                            .on_click(move |_, _, cx| {
                                let next = rk_click.clone();
                                st_r.update(cx, |s, cx| {
                                    s.store.fact_cloud.graph_relation_filter = Some(next);
                                    cx.notify();
                                });
                            })
                        })),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .when(!compact, |row| {
                            row.child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "Drag nodes · Drag background to pan · Scroll to zoom",
                                        "拖拽节点调位置 · 拖背景平移 · 滚轮缩放",
                                    )),
                            )
                        })
                        .child(
                            action_button(
                                "fc-graph-zoom-out",
                                "−",
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_zoom_out.update(cx, |s, cx| {
                                    s.store.fact_cloud.graph_zoom =
                                        (s.store.fact_cloud.graph_zoom - 0.15).clamp(0.45, 1.85);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            div()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child(format!("{}%", (zoom * 100.0).round() as i32)),
                        )
                        .child(
                            action_button(
                                "fc-graph-zoom-in",
                                "+",
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_zoom_in.update(cx, |s, cx| {
                                    s.store.fact_cloud.graph_zoom =
                                        (s.store.fact_cloud.graph_zoom + 0.15).clamp(0.45, 1.85);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "fc-graph-fit",
                                tr(locale, "Fit to view", "适配视图"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_fit.update(cx, |s, cx| {
                                    s.store.fact_cloud.fit_graph_to_bounds(world_min, world_max);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "fc-graph-reset",
                                tr(locale, "Reset layout", "重置布局"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_reset_layout.update(cx, |s, cx| {
                                    s.store.fact_cloud.reset_graph_layout();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Interactive Hybrid Viewport
        .child(if node_ids.is_empty() {
            v_flex()
                .flex_1()
                .w_full()
                .items_center()
                .justify_center()
                .rounded_xl()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .text_color(pal.text_muted)
                        .child(tr(
                            locale,
                            "No relation edges in this filter yet. Link edges via `fact revise --action link_edge` or M15 `fact_revise`.",
                            "当前筛选下暂无关系边，可通过 `fact revise --action link_edge` 或 M15 工具建立因果/前提关联。",
                        )),
                )
                .into_any_element()
        } else {
            div()
                .id("fc-graph-viewport")
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h(px(360.0))
                .overflow_hidden()
                .rounded_xl()
                .bg(pal.bg_sidebar)
                .border_1()
                .border_color(pal.border_subtle)
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                    let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                    st_bg_down.update(cx, |s, cx| {
                        let orig = s.store.fact_cloud.graph_pan;
                        s.store.fact_cloud.graph_drag = GraphDragState::Pan {
                            start_mouse: pos,
                            orig_pan: orig,
                        };
                        cx.notify();
                    });
                })
                .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                    let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                    let left_held = ev.pressed_button == Some(MouseButton::Left);
                    st_move.update(cx, |s, cx| {
                        if !left_held {
                            if !matches!(s.store.fact_cloud.graph_drag, GraphDragState::Idle) {
                                s.store.fact_cloud.graph_drag = GraphDragState::Idle;
                                cx.notify();
                            }
                            return;
                        }
                        let zoom_now = s.store.fact_cloud.graph_zoom.clamp(0.45, 1.85);
                        match &mut s.store.fact_cloud.graph_drag {
                            GraphDragState::Idle => {}
                            GraphDragState::Pan {
                                start_mouse,
                                orig_pan,
                            } => {
                                s.store.fact_cloud.graph_pan = (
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
                                s.store.fact_cloud.graph_node_offsets.insert(nid, next_off);
                                cx.notify();
                            }
                        }
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                    st_up.update(cx, |s, cx| {
                        let prev = std::mem::take(&mut s.store.fact_cloud.graph_drag);
                        if let GraphDragState::Node { node_id, moved, .. } = prev
                            && !moved
                        {
                            s.select_fact_cloud_fact_live(Some(node_id), cx);
                        }
                        cx.notify();
                    });
                })
                .on_mouse_up_out(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                    st_up_out.update(cx, |s, cx| {
                        if !matches!(s.store.fact_cloud.graph_drag, GraphDragState::Idle) {
                            s.store.fact_cloud.graph_drag = GraphDragState::Idle;
                            cx.notify();
                        }
                    });
                })
                .on_scroll(move |ev: &ScrollEvent, _, cx| {
                    let dy = f32::from(ev.delta.pixel_delta(px(24.0)).y);
                    if dy.abs() < 0.1 {
                        return;
                    }
                    let factor = if dy > 0.0 { 1.08 } else { 0.92 };
                    let mouse_x = f32::from(ev.position.x);
                    let mouse_y = f32::from(ev.position.y);
                    st_wheel.update(cx, |s, cx| {
                        let (ox, oy, bw, bh) = s.store.fact_cloud.graph_viewport_bounds;
                        let anchor = if bw > 40.0 && bh > 40.0 {
                            (mouse_x - ox, mouse_y - oy)
                        } else {
                            (bw * 0.5, bh * 0.5)
                        };
                        s.store.fact_cloud.zoom_graph_at(factor, anchor);
                        cx.notify();
                    });
                })
                // Layer 0: GPU Vector Canvas (dot grid + AND clusters + cubic Bezier arrows)
                .child(
                    canvas(
                        move |bounds: Bounds<Pixels>, window, cx| {
                            let ox = f32::from(bounds.origin.x);
                            let oy = f32::from(bounds.origin.y);
                            let bw = f32::from(bounds.size.width);
                            let bh = f32::from(bounds.size.height);
                            if bw > 40.0 && bh > 40.0 {
                                let prev = st_prepaint.read(cx).store.fact_cloud.graph_viewport_bounds;
                                if (prev.0 - ox).abs() > 2.0
                                    || (prev.1 - oy).abs() > 2.0
                                    || (prev.2 - bw).abs() > 2.0
                                    || (prev.3 - bh).abs() > 2.0
                                {
                                    let st_defer = st_prepaint.clone();
                                    window.defer(cx, move |_, cx| {
                                        st_defer.update(cx, |s, _| {
                                            s.store.fact_cloud.graph_viewport_bounds =
                                                (ox, oy, bw, bh);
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
                            let dot_color = pal.border.opacity(0.45);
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

                            // 2. AND-prerequisite cluster frames
                            for cl in &paint_clusters {
                                let tl = world_to_screen((cl.min_x, cl.min_y), pan, zoom);
                                let br = world_to_screen((cl.max_x, cl.max_y), pan, zoom);
                                let rect_bounds = Bounds::new(
                                    point(px(ox + tl.0), px(oy + tl.1)),
                                    Size {
                                        width: px((br.0 - tl.0).max(1.0)),
                                        height: px((br.1 - tl.1).max(1.0)),
                                    },
                                );
                                window.paint_quad(
                                    fill(rect_bounds, pal.warning_soft.opacity(0.42))
                                        .corner_radii(px(10.0)),
                                );
                                let mut border = PathBuilder::stroke(px(1.5))
                                    .dash_array(&[px(6.0), px(4.0)]);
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
                                    window.paint_path(path, pal.warning.opacity(0.8));
                                }
                            }

                            // 3. Smooth cubic Bezier edges + directional arrowheads
                            for e in &paint_edges {
                                let p0 = world_to_screen(e.from, pan, zoom);
                                let p1 = world_to_screen(e.to, pan, zoom);
                                let sx0 = ox + p0.0;
                                let sy0 = oy + p0.1;
                                let sx1 = ox + p1.0;
                                let sy1 = oy + p1.1;
                                let dx = sx1 - sx0;
                                let (c1x, c1y, c2x, c2y) = if dx >= -8.0 {
                                    let ctrl_dx = (dx.abs() * 0.45).max(36.0 * zoom);
                                    (sx0 + ctrl_dx, sy0, sx1 - ctrl_dx, sy1)
                                } else {
                                    // Back-edge / cycle: arch cleanly above both nodes so arrowhead tangent tracks curve.
                                    let arch = (58.0 * zoom).max((sy1 - sy0).abs() * 0.35);
                                    let ctrl_dx = (dx.abs() * 0.35).max(48.0 * zoom);
                                    (sx0 + ctrl_dx, sy0 - arch, sx1 - ctrl_dx, sy1 - arch)
                                };

                                let color = if e.highlighted {
                                    pal.accent
                                } else if e.dimmed {
                                    pal.text_muted.opacity(0.25)
                                } else if e.is_and {
                                    pal.warning
                                } else {
                                    pal.accent.opacity(0.78)
                                };
                                let width = if e.highlighted { 2.4 } else { 1.6 };
                                let mut pb = PathBuilder::stroke(px(width));
                                if e.is_and {
                                    pb = pb.dash_array(&[px(6.0), px(4.0)]);
                                }
                                pb.move_to(point(px(sx0), px(sy0)));
                                pb.cubic_bezier_to(
                                    point(px(sx1), px(sy1)),
                                    point(px(c1x), px(c1y)),
                                    point(px(c2x), px(c2y)),
                                );
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, color);
                                }

                                // Tangent-aligned arrowhead pointing along `p1 - c2`.
                                let mut tx = sx1 - c2x;
                                let mut ty = sy1 - c2y;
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
                                let ah = 6.5 * zoom.clamp(0.7, 1.3);
                                let back_x = sx1 - tx * ah * 1.45;
                                let back_y = sy1 - ty * ah * 1.45;
                                let wing = ah * 0.72;
                                let mut arrow = PathBuilder::fill();
                                arrow.move_to(point(px(sx1), px(sy1)));
                                arrow.line_to(point(
                                    px(back_x + nx * wing),
                                    px(back_y + ny * wing),
                                ));
                                arrow.line_to(point(
                                    px(back_x - nx * wing),
                                    px(back_y - ny * wing),
                                ));
                                arrow.line_to(point(px(sx1), px(sy1)));
                                if let Ok(path) = arrow.build() {
                                    window.paint_path(path, color);
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                // Layer 1a: AND-group labels
                .children(clusters.into_iter().map(|(gk, cl)| {
                    let pos = world_to_screen((cl.min_x + 8.0, cl.max_y - 18.0), pan, zoom);
                    div()
                        .absolute()
                        .left(px(pos.0))
                        .top(px(pos.1))
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_sm()
                        .bg(pal.warning_soft)
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.warning)
                        .child(match locale {
                            Locale::EnUs => format!("AND group: {gk}"),
                            Locale::ZhCn => format!("与条件组：{gk}"),
                        })
                }))
                // Layer 1b: Edge midpoint labels (hidden when zoomed far out to prevent overlap)
                .when(!compact_nodes, |vp| {
                    vp.children(visible_edges.iter().filter_map(|e| {
                        let a = *positions.get(&e.from_id)?;
                        let b = *positions.get(&e.to_id)?;
                        let mid = world_to_screen(
                            ((a.0 + NODE_W + b.0) * 0.5, (a.1 + b.1 + NODE_H) * 0.5),
                            pan,
                            zoom,
                        );
                        let lbl = match e.group_key.as_deref().filter(|g| !g.is_empty()) {
                            Some(g) => format!("{} [AND:{g}]", e.relation_kind.as_str()),
                            None => e.relation_kind.as_str().to_owned(),
                        };
                        Some(
                            div()
                                .absolute()
                                .left(px(mid.0 - 44.0))
                                .top(px(mid.1 - 16.0))
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(pal.bg_surface.opacity(0.92))
                                .border_1()
                                .border_color(pal.border_subtle)
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(lbl),
                        )
                    }))
                })
                // Layer 1c: Interactive draggable native GPUI node cards
                .children(node_ids.into_iter().filter_map(|nid| {
                    let world = *positions.get(&nid)?;
                    let scr = world_to_screen(world, pan, zoom);
                    let fact_opt = facts_by_id.get(nid.as_str()).copied();
                    let is_sel = selected_id.as_deref() == Some(nid.as_str());
                    let in_chain = !has_focus || causal_nodes.contains(&nid);
                    let title = fact_opt
                        .map(|f| f.title.clone())
                        .unwrap_or_else(|| nid.clone());
                    let subtitle = fact_opt
                        .map(|f| format!("{} · {}", f.vault, f.verification_status.as_str()))
                        .unwrap_or_else(|| tr(locale, "external entity", "外部拓扑节点").to_owned());

                    let st_node_down = app_state.clone();
                    let st_node_hover = app_state.clone();
                    let nid_down = nid.clone();
                    let nid_hover = nid.clone();

                    Some(
                        v_flex()
                            .id(ElementId::Name(format!("fc-graph-node-{nid}").into()))
                            .absolute()
                            .left(px(scr.0))
                            .top(px(scr.1))
                            .w(px(NODE_W * zoom))
                            .h(px(NODE_H * zoom))
                            .overflow_hidden()
                            .when(compact_nodes, |c| c.px_1p5().py_1().justify_center())
                            .when(tight_nodes, |c| c.px_2().py_1().justify_center().gap_0p5())
                            .when(!compact_nodes && !tight_nodes, |c| {
                                c.px_2p5().py_2().justify_center().gap_0p5()
                            })
                            .cursor_grab()
                            .rounded_lg()
                            .bg(if is_sel {
                                pal.accent_soft
                            } else {
                                pal.bg_surface
                            })
                            .border_1()
                            .border_color(if is_sel {
                                pal.accent
                            } else if fact_opt.is_some() {
                                pal.border
                            } else {
                                pal.border_subtle
                            })
                            .when(!in_chain, |card| card.opacity(0.35))
                            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                                let id = nid_down.clone();
                                st_node_down.update(cx, |s, cx| {
                                    let orig = s
                                        .store
                                        .fact_cloud
                                        .graph_node_offsets
                                        .get(&id)
                                        .copied()
                                        .unwrap_or((0.0, 0.0));
                                    s.store.fact_cloud.graph_drag = GraphDragState::Node {
                                        node_id: id,
                                        start_mouse: pos,
                                        orig_offset: orig,
                                        moved: false,
                                    };
                                    cx.notify();
                                });
                            })
                            .on_hover(move |hovered, _, cx| {
                                let id = nid_hover.clone();
                                st_node_hover.update(cx, |s, cx| {
                                    if *hovered {
                                        s.store.fact_cloud.graph_hovered_node = Some(id);
                                    } else if s.store.fact_cloud.graph_hovered_node.as_deref()
                                        == Some(id.as_str())
                                    {
                                        s.store.fact_cloud.graph_hovered_node = None;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(if compact_nodes {
                                        pal.fonts.micro
                                    } else {
                                        pal.fonts.xs
                                    })
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(pal.text_primary)
                                    .truncate()
                                    .child(title),
                            )
                            .when(!compact_nodes, |card| {
                                card.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .truncate()
                                        .child(subtitle),
                                )
                            })
                            .test_support(),
                    )
                }))
                .test_support()
                .into_any_element()
        })
        .into_any_element()
}
