//! Pure-Rust GPUI interactive 2D Vector Topology Canvas & Coverage Matrix view inside
//! `PrimaryMode::Assets`.
//!
//! - Bottom layer: GPU `canvas()` drawing a pan/zoom dot grid, soft topological depth layer
//!   bands (`L0`, `L1`, `L2`, ...), smooth cubic Bezier directed edges color-coded by
//!   `LinkState`, outer glow strokes on shortest-path hops, and tangent-aligned filled
//!   arrowheads.
//! - Top layer: native interactive GPUI asset node cards supporting drag repositioning,
//!   background canvas panning, scroll-wheel & button zoom (`0.45x..=1.85x`), edge state/rel
//!   filters, hover neighborhood highlighting, clickable shortest-path tracing, and a
//!   Coverage Matrix subview (including uncovered candidate pairs).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gpui_kit::{
    Bounds, FontWeight, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, ScrollEvent, Size, canvas, fill, point, px, size,
};
use qioqio_assets::{AssetGraphNode, AssetLink, LinkState, Sensitivity};

use super::super::*;
use super::{badge_pill, kind_icon, kind_label};
use crate::state::{AssetGraphSubView, GraphDragState};

const NODE_W: f32 = 192.0;
const NODE_H: f32 = 72.0;
const COL_GAP: f32 = 72.0;
const ROW_GAP: f32 = 30.0;
const ORIGIN_X: f32 = 16.0;
const ORIGIN_Y: f32 = 38.0;

fn link_state_colors(state: LinkState, pal: &DesktopPalette) -> (Hsla, Hsla) {
    match state {
        LinkState::Verified => (pal.success, pal.success_soft),
        LinkState::Failed => (pal.danger, pal.danger_soft),
        LinkState::Untested => (pal.warning, pal.warning_soft),
        LinkState::Discovered => (pal.accent, pal.accent_soft),
        LinkState::Obsolete => (pal.text_muted, pal.bg_canvas),
    }
}

fn world_to_screen(pt: (f32, f32), pan: (f32, f32), zoom: f32) -> (f32, f32) {
    (pt.0 * zoom + pan.0, pt.1 * zoom + pan.1)
}

#[derive(Clone)]
struct PaintLayerBand {
    depth: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    count: usize,
}

#[derive(Clone)]
struct PaintEdgeSpec {
    from: (f32, f32),
    to: (f32, f32),
    ctrl1: (f32, f32),
    ctrl2: (f32, f32),
    state: LinkState,
    on_path: bool,
    highlighted: bool,
    dimmed: bool,
}

fn compute_layered_positions(
    nodes: &[AssetGraphNode],
    offsets: &HashMap<String, (f32, f32)>,
) -> (HashMap<String, (f32, f32)>, Vec<PaintLayerBand>) {
    let mut by_col: BTreeMap<usize, Vec<&AssetGraphNode>> = BTreeMap::new();
    for node in nodes {
        by_col.entry(node.depth).or_default().push(node);
    }

    let max_rows = by_col.values().map(Vec::len).max().unwrap_or(1);
    let band_h = (max_rows as f32 * (NODE_H + ROW_GAP) - ROW_GAP + 36.0).max(NODE_H + 40.0);

    let mut positions = HashMap::with_capacity(nodes.len());
    let mut bands = Vec::with_capacity(by_col.len());
    for (col_idx, (depth, col_nodes)) in by_col.into_iter().enumerate() {
        let col_x = ORIGIN_X + col_idx as f32 * (NODE_W + COL_GAP);
        let col_count = col_nodes.len();
        // Vertically center shorter layers relative to the tallest layer for balanced symmetry.
        let col_h = col_count as f32 * (NODE_H + ROW_GAP) - ROW_GAP;
        let total_h = max_rows as f32 * (NODE_H + ROW_GAP) - ROW_GAP;
        let y_pad = ((total_h - col_h) * 0.5).max(0.0);

        bands.push(PaintLayerBand {
            depth,
            x: col_x - 14.0,
            y: ORIGIN_Y - 26.0,
            w: NODE_W + 28.0,
            h: band_h,
            count: col_count,
        });

        for (row_idx, node) in col_nodes.into_iter().enumerate() {
            let base_x = col_x;
            let base_y = ORIGIN_Y + y_pad + row_idx as f32 * (NODE_H + ROW_GAP);
            let (dx, dy) = offsets.get(&node.id).copied().unwrap_or((0.0, 0.0));
            positions.insert(node.id.clone(), (base_x + dx, base_y + dy));
        }
    }
    (positions, bands)
}

type WorldPoint = (f32, f32);
type EdgeBezier = (WorldPoint, WorldPoint, WorldPoint, WorldPoint);

/// Computes world-space anchor points and cubic Bezier control points between two node rectangles.
fn compute_edge_geometry(
    src_pos: WorldPoint,
    dst_pos: WorldPoint,
    parallel_idx: usize,
    parallel_total: usize,
) -> EdgeBezier {
    let spread = if parallel_total > 1 {
        let centered = parallel_idx as f32 - (parallel_total as f32 - 1.0) * 0.5;
        centered * 18.0
    } else {
        0.0
    };

    let src_cx = src_pos.0 + NODE_W * 0.5;
    let dst_cx = dst_pos.0 + NODE_W * 0.5;
    let same_col = (dst_cx - src_cx).abs() < NODE_W * 0.65;

    if same_col {
        // Vertical / same-column edge: arc cleanly around the right side of the column.
        let from = (src_pos.0 + NODE_W, src_pos.1 + NODE_H * 0.5 + spread * 0.4);
        let to = (dst_pos.0 + NODE_W, dst_pos.1 + NODE_H * 0.5 + spread * 0.4);
        let arc_out = 56.0 + spread.abs();
        (
            from,
            to,
            (from.0 + arc_out, from.1),
            (to.0 + arc_out, to.1),
        )
    } else if dst_cx >= src_cx {
        // Forward left-to-right edge.
        let from = (src_pos.0 + NODE_W, src_pos.1 + NODE_H * 0.5 + spread * 0.35);
        let to = (dst_pos.0, dst_pos.1 + NODE_H * 0.5 + spread * 0.35);
        let ctrl_dx = ((to.0 - from.0).abs() * 0.45).max(44.0);
        (
            from,
            to,
            (from.0 + ctrl_dx, from.1 + spread * 0.6),
            (to.0 - ctrl_dx, to.1 + spread * 0.6),
        )
    } else {
        // Backward right-to-left edge (e.g., cycle or user dragged destination left of source).
        let from = (src_pos.0, src_pos.1 + NODE_H * 0.5 + spread * 0.35);
        let to = (dst_pos.0 + NODE_W, dst_pos.1 + NODE_H * 0.5 + spread * 0.35);
        let ctrl_dx = ((from.0 - to.0).abs() * 0.45).max(44.0);
        (
            from,
            to,
            (from.0 - ctrl_dx, from.1 + spread * 0.6),
            (to.0 + ctrl_dx, to.1 + spread * 0.6),
        )
    }
}

/// Evaluates cubic Bezier `B(t)` at parameter `t in [0, 1]`.
fn cubic_bezier_eval(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p1: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    let uu = u * u;
    let uuu = uu * u;
    let tt = t * t;
    let ttt = tt * t;
    (
        uuu * p0.0 + 3.0 * uu * t * c1.0 + 3.0 * u * tt * c2.0 + ttt * p1.0,
        uuu * p0.1 + 3.0 * uu * t * c1.1 + 3.0 * u * tt * c2.1 + ttt * p1.1,
    )
}

fn edge_stroke_color(spec: &PaintEdgeSpec, pal: &DesktopPalette) -> Hsla {
    if spec.on_path {
        return pal.success;
    }
    let (base_fg, _) = link_state_colors(spec.state, pal);
    if spec.dimmed {
        base_fg.opacity(0.20)
    } else if spec.highlighted {
        base_fg
    } else {
        base_fg.opacity(0.82)
    }
}

pub(super) fn render_assets_graph_view(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let subview = assets_state.graph_subview;
    let selected_id = assets_state.selected_asset_id.clone();
    let path_source_id = assets_state.path_source_id.clone();
    let graph = assets_state.graph_snapshot.clone().unwrap_or_default();
    let matrix = assets_state.matrix_snapshot.clone().unwrap_or_default();
    let path_res = assets_state.path_result.clone();
    let pan = assets_state.graph_pan;
    let zoom = assets_state.graph_zoom.clamp(0.45, 1.85);
    let state_filter = assets_state.graph_state_filter;
    let rel_filter = assets_state.graph_rel_filter.clone();

    let subview_idx = match subview {
        AssetGraphSubView::Topology => 0,
        AssetGraphSubView::Matrix => 1,
    };

    if graph.nodes.is_empty() {
        return v_flex()
            .id("assets-graph-root")
            .flex_1()
            .w_full()
            .h_full()
            .items_center()
            .justify_center()
            .p_6()
            .gap_2()
            .child(
                Icon::new(LucideIcon::GitFork)
                    .size(pal.icon(28.0))
                    .text_color(pal.text_muted),
            )
            .child(
                div()
                    .text_size(pal.fonts.sm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_primary)
                    .child(tr(locale, "No asset graph nodes yet", "当前作用域暂无资产图谱节点")),
            )
            .child(
                div()
                    .text_size(pal.fonts.xs)
                    .text_color(pal.text_muted)
                    .child(tr(
                        locale,
                        "Create entities and directed AssetLinks via asset_write or import assets first.",
                        "通过 asset_write 建立实体与有向关联，或先导入本地资产。",
                    )),
            )
            .test_support()
            .into_any_element();
    }

    let path_node_ids: HashSet<String> = path_res
        .as_ref()
        .filter(|p| p.found)
        .map(|p| p.nodes.iter().map(|n| n.id.clone()).collect())
        .unwrap_or_default();
    let path_edge_ids: HashSet<String> = path_res
        .as_ref()
        .filter(|p| p.found)
        .map(|p| p.steps.iter().map(|e| e.id.clone()).collect())
        .unwrap_or_default();
    let path_dst_id: Option<String> = path_res
        .as_ref()
        .filter(|p| p.found && !p.steps.is_empty())
        .map(|p| p.dst_id.clone());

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

    // Count parallel edges between the same unordered node pair to fan curves apart cleanly.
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

    let mut paint_edges: Vec<PaintEdgeSpec> = Vec::with_capacity(visible_edges.len());
    let mut edge_labels: Vec<(AssetLink, (f32, f32), bool, bool)> =
        Vec::with_capacity(visible_edges.len());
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
        let in_hover = has_hover_focus
            && neighborhood.contains(&e.src_id)
            && neighborhood.contains(&e.dst_id);
        let highlighted = on_path || in_hover;
        let dimmed = if has_hover_focus {
            !in_hover && !on_path
        } else if has_active_path {
            !on_path
        } else {
            false
        };

        let mid_world = cubic_bezier_eval(from, ctrl1, ctrl2, to, 0.5);
        edge_labels.push((e.clone(), mid_world, on_path, dimmed));
        paint_edges.push(PaintEdgeSpec {
            from,
            to,
            ctrl1,
            ctrl2,
            state: e.state,
            on_path,
            highlighted,
            dimmed,
        });
    }

    let st_subview = app_state.clone();
    let st_pin = app_state.clone();
    let st_clear = app_state.clone();
    let st_zoom_out = app_state.clone();
    let st_zoom_in = app_state.clone();
    let st_fit_layout = app_state.clone();
    let st_reset_layout = app_state.clone();
    let st_state_all = app_state.clone();
    let st_rel_all = app_state.clone();
    let pin_target = selected_id.clone();

    let body: AnyElement = match subview {
        AssetGraphSubView::Topology => {
            let st_bg_down = app_state.clone();
            let st_move = app_state.clone();
            let st_up = app_state.clone();
            let st_wheel = app_state.clone();
            let bands_for_paint = layer_bands.clone();
            let bands_for_labels = layer_bands;

            v_flex()
                .id("assets-graph-topology")
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h(px(420.0))
                .gap_2()
                // Compact filter & viewport toolbar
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
                                .gap_1()
                                .flex_wrap()
                                .child(
                                    action_button(
                                        "assets-graph-state-all",
                                        format!(
                                            "{} ({})",
                                            tr(locale, "All States", "全部状态"),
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
                                            s.store.assets.graph_state_filter = None;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .children(
                                    [
                                        (LinkState::Verified, "assets-graph-state-verified"),
                                        (LinkState::Discovered, "assets-graph-state-discovered"),
                                        (LinkState::Untested, "assets-graph-state-untested"),
                                        (LinkState::Failed, "assets-graph-state-failed"),
                                    ]
                                    .into_iter()
                                    .map(|(st_val, btn_id)| {
                                        let active = state_filter == Some(st_val);
                                        let st_c = app_state.clone();
                                        action_button(
                                            btn_id,
                                            st_val.as_str(),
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
                                                s.store.assets.graph_state_filter =
                                                    if s.store.assets.graph_state_filter
                                                        == Some(st_val)
                                                    {
                                                        None
                                                    } else {
                                                        Some(st_val)
                                                    };
                                                cx.notify();
                                            });
                                        })
                                    }),
                                )
                                .when(!all_rels.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .h(px(14.0))
                                            .w(px(1.0))
                                            .mx_1()
                                            .bg(pal.border_subtle),
                                    )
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
                                                s.store.assets.graph_rel_filter = None;
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .children(all_rels.iter().take(6).map(|rel| {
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
                                            let next = rel_click.clone();
                                            st_r.update(cx, |s, cx| {
                                                s.store.assets.graph_rel_filter =
                                                    if s.store.assets.graph_rel_filter.as_deref()
                                                        == Some(next.as_str())
                                                    {
                                                        None
                                                    } else {
                                                        Some(next)
                                                    };
                                                cx.notify();
                                            });
                                        })
                                    }))
                                }),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(tr(
                                            locale,
                                            "Drag nodes · Pan canvas · Scroll zoom",
                                            "拖拽节点 · 拖背景平移 · 滚轮缩放",
                                        )),
                                )
                                .child(
                                    action_button(
                                        "assets-graph-zoom-out",
                                        "−",
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_zoom_out.update(cx, |s, cx| {
                                            s.store.assets.graph_zoom =
                                                (s.store.assets.graph_zoom - 0.15)
                                                    .clamp(0.45, 1.85);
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
                                        st_zoom_in.update(cx, |s, cx| {
                                            s.store.assets.graph_zoom =
                                                (s.store.assets.graph_zoom + 0.15)
                                                    .clamp(0.45, 1.85);
                                            cx.notify();
                                        });
                                    }),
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
                                        st_fit_layout.update(cx, |s, cx| {
                                            s.store.assets.fit_graph_layout();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "assets-graph-reset-layout",
                                        tr(locale, "Reset Layout", "重置布局"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_reset_layout.update(cx, |s, cx| {
                                            s.store.assets.reset_graph_layout();
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Interactive 2D Vector GPUI Canvas Viewport
                .child(
                    div()
                        .id("assets-graph-canvas-viewport")
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h(px(400.0))
                        .overflow_hidden()
                        .rounded_xl()
                        .bg(pal.bg_sidebar)
                        .border_1()
                        .border_color(pal.border_subtle)
                        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                            let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                            st_bg_down.update(cx, |s, cx| {
                                let orig = s.store.assets.graph_pan;
                                s.store.assets.graph_drag = GraphDragState::Pan {
                                    start_mouse: pos,
                                    orig_pan: orig,
                                };
                                cx.notify();
                            });
                        })
                        .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                            let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                            st_move.update(cx, |s, cx| {
                                let zoom_now = s.store.assets.graph_zoom.clamp(0.45, 1.85);
                                match &mut s.store.assets.graph_drag {
                                    GraphDragState::Idle => {}
                                    GraphDragState::Pan {
                                        start_mouse,
                                        orig_pan,
                                    } => {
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
                            st_wheel.update(cx, |s, cx| {
                                s.store.assets.graph_zoom =
                                    (s.store.assets.graph_zoom * factor).clamp(0.45, 1.85);
                                cx.notify();
                            });
                        })
                        // Layer 0: GPU Vector Canvas (dot grid + layer bands + cubic Bezier edges + arrowheads)
                        .child(
                            canvas(
                                |_, _, _| (),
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

                                    // 2. Soft topological layer column bands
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
                                            fill(rect_bounds, pal.bg_canvas.opacity(0.45))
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
                                            window.paint_path(path, pal.border.opacity(0.42));
                                        }
                                    }

                                    // 3. Smooth cubic Bezier directed edges + tangent-aligned arrowheads
                                    // Paint dimmed edges first, then normal, then highlighted/path on top.
                                    let mut ordered: Vec<&PaintEdgeSpec> =
                                        paint_edges.iter().collect();
                                    ordered.sort_by_key(|e| {
                                        if e.on_path {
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
                                            LinkState::Untested
                                                | LinkState::Failed
                                                | LinkState::Obsolete
                                        ) && !e.on_path;

                                        // Outer vector glow for shortest-path edges
                                        if e.on_path {
                                            let mut glow =
                                                PathBuilder::stroke(px(6.5 * zoom.clamp(0.7, 1.3)));
                                            glow.move_to(p0);
                                            glow.cubic_bezier_to(p1, pc1, pc2);
                                            if let Ok(path) = glow.build() {
                                                window.paint_path(path, pal.success.opacity(0.24));
                                            }
                                        }

                                        let stroke_w = if e.on_path {
                                            2.8
                                        } else if e.highlighted {
                                            2.3
                                        } else {
                                            1.7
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
                                        let ah = if e.on_path { 8.0 } else { 6.5 }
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
                                .text_color(pal.text_muted)
                                .child(format!(
                                    "{} L{} · {}",
                                    tr(locale, "Layer", "层级"),
                                    band.depth,
                                    band.count
                                ))
                        }))
                        // Layer 1b: Edge midpoint relation + state badges (clickable to focus dst)
                        .children(edge_labels.into_iter().map(|(edge, mid_world, on_path, dimmed)| {
                            let scr = world_to_screen(mid_world, pan, zoom);
                            let (fg, bg) = link_state_colors(edge.state, &pal);
                            let dst_click = edge.dst_id.clone();
                            let st_edge = app_state.clone();
                            div()
                                .id(ElementId::Name(format!("asset-canvas-edge-{}", edge.id).into()))
                                .absolute()
                                .left(px(scr.0 - 46.0))
                                .top(px(scr.1 - 11.0))
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(if on_path {
                                    pal.success_soft
                                } else {
                                    bg.opacity(0.92)
                                })
                                .border_1()
                                .border_color(if on_path {
                                    pal.success
                                } else {
                                    fg.opacity(0.45)
                                })
                                .when(dimmed, |lbl| lbl.opacity(0.28))
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(if on_path { pal.success } else { fg })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, _, cx| {
                                    let id = dst_click.clone();
                                    st_edge.update(cx, |s, cx| {
                                        s.store.select_asset(Some(id));
                                        cx.notify();
                                    });
                                })
                                .child(format!("{} · {}", edge.rel, edge.state.as_str()))
                        }))
                        // Layer 1c: Interactive draggable native GPUI asset node cards
                        .children(graph.nodes.iter().filter_map(|node| {
                            let world = *positions.get(&node.id)?;
                            let scr = world_to_screen(world, pan, zoom);
                            let is_sel = selected_id.as_deref() == Some(node.id.as_str());
                            let is_src = path_source_id.as_deref() == Some(node.id.as_str());
                            let is_dst = path_dst_id.as_deref() == Some(node.id.as_str());
                            let on_path = path_node_ids.contains(&node.id);
                            let in_hover = !has_hover_focus || neighborhood.contains(&node.id);
                            let dimmed = if has_hover_focus {
                                !in_hover && !on_path
                            } else if has_active_path {
                                !on_path
                            } else {
                                false
                            };

                            let border_col = if is_sel || is_src {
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
                            } else {
                                pal.bg_surface
                            };

                            let nid_down = node.id.clone();
                            let nid_hover = node.id.clone();
                            let st_down = app_state.clone();
                            let st_hover = app_state.clone();

                            Some(
                                v_flex()
                                    .id(ElementId::Name(
                                        format!("asset-graph-node-{}", node.id).into(),
                                    ))
                                    .absolute()
                                    .left(px(scr.0))
                                    .top(px(scr.1))
                                    .w(px(NODE_W * zoom))
                                    .h(px(NODE_H * zoom))
                                    .px_2p5()
                                    .py_2()
                                    .justify_between()
                                    .gap_1()
                                    .cursor_grab()
                                    .rounded_lg()
                                    .bg(bg_col)
                                    .border_1()
                                    .border_color(border_col)
                                    .when(dimmed, |card| card.opacity(0.32))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        move |ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let pos = (
                                                f32::from(ev.position.x),
                                                f32::from(ev.position.y),
                                            );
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
                                        },
                                    )
                                    .on_hover(move |hovered, _, cx| {
                                        let id = nid_hover.clone();
                                        st_hover.update(cx, |s, cx| {
                                            if *hovered {
                                                s.store.assets.graph_hovered_node = Some(id);
                                            } else if s
                                                .store
                                                .assets
                                                .graph_hovered_node
                                                .as_deref()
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
                                            .gap_1p5()
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        Icon::new(kind_icon(node.kind))
                                                            .size(pal.icon(13.0))
                                                            .text_color(if is_sel || is_src {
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
                                                            .text_size(pal.fonts.xs)
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pal.text_primary)
                                                            .truncate()
                                                            .child(node.title.clone()),
                                                    ),
                                            )
                                            .when(node.sensitivity == Sensitivity::Secret, |row| {
                                                row.child(
                                                    Icon::new(LucideIcon::Lock)
                                                        .size(pal.icon(11.0))
                                                        .text_color(pal.danger),
                                                )
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.text_muted)
                                                    .truncate()
                                                    .child(format!(
                                                        "L{} · {}",
                                                        node.depth,
                                                        kind_label(node.kind, locale)
                                                    )),
                                            )
                                            .child(
                                                h_flex()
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
                                    .test_support(),
                            )
                        }))
                        .test_support(),
                )
                .test_support()
                .into_any_element()
        }
        AssetGraphSubView::Matrix => div()
            .id("assets-graph-matrix-scroll")
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .id("assets-graph-matrix")
                    .w_full()
                    .gap_4()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_secondary)
                                    .child(format!(
                                        "{} ({})",
                                        tr(locale, "Coverage Matrix Rows", "已记录关系矩阵"),
                                        matrix.rows.len()
                                    )),
                            )
                            .children(matrix.rows.iter().enumerate().map(|(idx, row)| {
                                let (fg, bg) = link_state_colors(row.state, &pal);
                                let src_click = row.src_id.clone();
                                let dst_click = row.dst_id.clone();
                                let st_src = app_state.clone();
                                let st_dst = app_state.clone();

                                h_flex()
                                    .id(("asset-matrix-row", idx))
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .rounded_md()
                                    .bg(pal.bg_surface)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .child(
                                        div()
                                            .id(("asset-matrix-src", idx))
                                            .cursor_pointer()
                                            .text_size(pal.fonts.xs)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.accent)
                                            .on_click(move |_, _, cx| {
                                                let id = src_click.clone();
                                                st_src.update(cx, |s, cx| {
                                                    s.store.select_asset(Some(id));
                                                    cx.notify();
                                                });
                                            })
                                            .child(row.src_title.clone()),
                                    )
                                    .child(badge_pill(
                                        &row.rel,
                                        pal.text_primary,
                                        pal.bg_canvas,
                                        &pal,
                                    ))
                                    .child(
                                        div()
                                            .id(("asset-matrix-dst", idx))
                                            .cursor_pointer()
                                            .text_size(pal.fonts.xs)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.accent)
                                            .on_click(move |_, _, cx| {
                                                let id = dst_click.clone();
                                                st_dst.update(cx, |s, cx| {
                                                    s.store.select_asset(Some(id));
                                                    cx.notify();
                                                });
                                            })
                                            .child(row.dst_title.clone()),
                                    )
                                    .child(badge_pill(row.state.as_str(), fg, bg, &pal))
                                    .when(!row.note.trim().is_empty(), |r| {
                                        r.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(120.0))
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .truncate()
                                                .child(row.note.clone()),
                                        )
                                    })
                            })),
                    )
                    .when(!matrix.missing_pairs.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.warning)
                                        .child(format!(
                                            "{} ({})",
                                            tr(
                                                locale,
                                                "Uncovered Candidate Pairs",
                                                "尚未覆盖的候选组合"
                                            ),
                                            matrix.missing_pairs.len()
                                        )),
                                )
                                .children(matrix.missing_pairs.iter().take(48).enumerate().map(
                                    |(idx, pair)| {
                                        h_flex()
                                            .id(("asset-matrix-missing", idx))
                                            .w_full()
                                            .px_3()
                                            .py_1p5()
                                            .gap_2()
                                            .items_center()
                                            .rounded_md()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.xs)
                                                    .text_color(pal.text_primary)
                                                    .child(pair.src_title.clone()),
                                            )
                                            .child(
                                                Icon::new(LucideIcon::ArrowRight)
                                                    .size(pal.icon(11.0))
                                                    .text_color(pal.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.xs)
                                                    .text_color(pal.text_primary)
                                                    .child(pair.dst_title.clone()),
                                            )
                                            .child(badge_pill(
                                                tr(locale, "unlinked", "未关联"),
                                                pal.warning,
                                                pal.warning_soft,
                                                &pal,
                                            ))
                                    },
                                )),
                        )
                    })
                    .test_support(),
            )
            .into_any_element(),
    };

    v_flex()
        .id("assets-graph-root")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .p_4()
        .gap_2p5()
        // Top summary + Topology/Matrix toggle + Shortest-Path controls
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
                        .child(segmented_control(
                            "assets-graph-subview-toggle",
                            vec![
                                SegmentedOption {
                                    id: "assets-graph-subview-topology".into(),
                                    label: AssetGraphSubView::Topology.label_for(locale).into(),
                                    icon: Some(LucideIcon::GitFork),
                                },
                                SegmentedOption {
                                    id: "assets-graph-subview-matrix".into(),
                                    label: AssetGraphSubView::Matrix.label_for(locale).into(),
                                    icon: Some(LucideIcon::Layers),
                                },
                            ],
                            subview_idx,
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                let next = if idx == 0 {
                                    AssetGraphSubView::Topology
                                } else {
                                    AssetGraphSubView::Matrix
                                };
                                st_subview.update(cx, |s, cx| {
                                    s.store.set_assets_graph_subview(next);
                                    cx.notify();
                                });
                            },
                        ))
                        .child(badge_pill(
                            &format!(
                                "{}: {}",
                                tr(locale, "Nodes", "节点"),
                                graph.nodes.len()
                            ),
                            pal.text_primary,
                            pal.bg_surface,
                            &pal,
                        ))
                        .child(badge_pill(
                            &format!(
                                "{}: {}",
                                tr(locale, "Edges", "关系"),
                                graph.edges.len()
                            ),
                            pal.accent,
                            pal.accent_soft,
                            &pal,
                        ))
                        .child(badge_pill(
                            &format!(
                                "{}: {}",
                                tr(locale, "Verified", "已验证"),
                                graph.summary.verified
                            ),
                            pal.success,
                            pal.success_soft,
                            &pal,
                        ))
                        .when(graph.summary.untested > 0, |row| {
                            row.child(badge_pill(
                                &format!(
                                    "{}: {}",
                                    tr(locale, "Untested", "待验证"),
                                    graph.summary.untested
                                ),
                                pal.warning,
                                pal.warning_soft,
                                &pal,
                            ))
                        })
                        .when(graph.summary.failed > 0, |row| {
                            row.child(badge_pill(
                                &format!(
                                    "{}: {}",
                                    tr(locale, "Failed", "失败"),
                                    graph.summary.failed
                                ),
                                pal.danger,
                                pal.danger_soft,
                                &pal,
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            action_button(
                                "assets-graph-pin-source",
                                tr(locale, "Set Path Source", "设为路径起点"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(pin_target.is_none())
                            .on_click(move |_, _, cx| {
                                let src = pin_target.clone();
                                st_pin.update(cx, |s, cx| {
                                    s.store.set_assets_path_source(src);
                                    cx.notify();
                                });
                            }),
                        )
                        .when(path_source_id.is_some(), |row| {
                            row.child(
                                action_button(
                                    "assets-graph-clear-path",
                                    tr(locale, "Clear Path", "清除路径"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_clear.update(cx, |s, cx| {
                                        s.store.set_assets_path_source(None);
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                ),
        )
        // Optional shortest-path highlight banner
        .when_some(path_res, |col, path| {
            let chain_text = if path.found {
                if path.steps.is_empty() {
                    format!(
                        "{}: {}",
                        tr(locale, "Path source selected", "已锁定起点"),
                        path.nodes
                            .first()
                            .map_or(path.src_id.as_str(), |n| n.title.as_str())
                    )
                } else {
                    let mut parts = vec![path.nodes[0].title.clone()];
                    for (step, node) in path.steps.iter().zip(path.nodes.iter().skip(1)) {
                        parts.push(format!("--({})--> {}", step.rel, node.title));
                    }
                    format!(
                        "{} ({} {}): {}",
                        tr(locale, "Shortest Path", "最短路径"),
                        path.hop_count,
                        tr(locale, "hops", "跳"),
                        parts.join(" ")
                    )
                }
            } else {
                tr(
                    locale,
                    "No directed path found from pinned source to selected node.",
                    "从已锁定起点到当前选中节点暂未找到可达有向路径。",
                )
                .to_owned()
            };
            let (fg, bg) = if path.found {
                (pal.success, pal.success_soft)
            } else {
                (pal.warning, pal.warning_soft)
            };
            col.child(
                div()
                    .id("assets-graph-path-banner")
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(fg.opacity(0.4))
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.xs)
                    .text_color(fg)
                    .child(chain_text)
                    .test_support(),
            )
        })
        .child(body)
        .test_support()
        .into_any_element()
}
