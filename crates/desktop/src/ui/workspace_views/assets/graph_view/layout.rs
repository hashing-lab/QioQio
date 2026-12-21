//! Geometry, layered layout, cubic Bezier routing, and localized LinkState palette helpers
//! shared by the 2D Asset Topology Canvas and Coverage Matrix.

use std::collections::{BTreeMap, HashMap};

use gpui_kit::Hsla;
use qioqio_assets::{AssetGraphNode, LinkState};

use crate::i18n::{Locale, tr};
use crate::state::app_state::assets::{
    ASSET_GRAPH_COL_GAP, ASSET_GRAPH_NODE_H, ASSET_GRAPH_NODE_W, ASSET_GRAPH_ORIGIN_X,
    ASSET_GRAPH_ORIGIN_Y, ASSET_GRAPH_ROW_GAP,
};
use crate::theme::DesktopPalette;

pub(super) const NODE_W: f32 = ASSET_GRAPH_NODE_W;
pub(super) const NODE_H: f32 = ASSET_GRAPH_NODE_H;
pub(super) const COL_GAP: f32 = ASSET_GRAPH_COL_GAP;
pub(super) const ROW_GAP: f32 = ASSET_GRAPH_ROW_GAP;
pub(super) const ORIGIN_X: f32 = ASSET_GRAPH_ORIGIN_X;
pub(super) const ORIGIN_Y: f32 = ASSET_GRAPH_ORIGIN_Y;

pub(super) type WorldPoint = (f32, f32);
pub(super) type EdgeBezier = (WorldPoint, WorldPoint, WorldPoint, WorldPoint);

#[derive(Clone)]
pub(super) struct PaintLayerBand {
    pub depth: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub count: usize,
}

#[derive(Clone)]
pub(super) struct PaintEdgeSpec {
    pub from: WorldPoint,
    pub to: WorldPoint,
    pub ctrl1: WorldPoint,
    pub ctrl2: WorldPoint,
    pub state: LinkState,
    pub on_path: bool,
    pub selected: bool,
    pub highlighted: bool,
    pub dimmed: bool,
}

pub(super) fn link_state_colors(state: LinkState, pal: &DesktopPalette) -> (Hsla, Hsla) {
    match state {
        LinkState::Verified => (pal.success, pal.success_soft),
        LinkState::Failed => (pal.danger, pal.danger_soft),
        LinkState::Untested => (pal.warning, pal.warning_soft),
        LinkState::Discovered => (pal.accent, pal.accent_soft),
        LinkState::Obsolete => (pal.text_muted, pal.bg_canvas),
    }
}

pub(in crate::ui::workspace_views::assets) fn link_state_label(
    state: LinkState,
    locale: Locale,
) -> &'static str {
    match state {
        LinkState::Verified => tr(locale, "Verified", "已验证"),
        LinkState::Discovered => tr(locale, "Discovered", "已发现"),
        LinkState::Untested => tr(locale, "Untested", "待验证"),
        LinkState::Failed => tr(locale, "Failed", "失败"),
        LinkState::Obsolete => tr(locale, "Obsolete", "已过时"),
    }
}

pub(super) fn world_to_screen(pt: WorldPoint, pan: (f32, f32), zoom: f32) -> (f32, f32) {
    (pt.0 * zoom + pan.0, pt.1 * zoom + pan.1)
}

pub(super) fn compute_layered_positions(
    nodes: &[AssetGraphNode],
    offsets: &HashMap<String, (f32, f32)>,
) -> (HashMap<String, WorldPoint>, Vec<PaintLayerBand>) {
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

/// Computes world-space anchor points and cubic Bezier control points between two node rectangles,
/// including self-loops, same-column arcs, forward edges, and backward cycles.
pub(super) fn compute_edge_geometry(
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

    // Self-loop: crisp arch over the top-right shoulder of the node.
    if (src_pos.0 - dst_pos.0).abs() < 1.0 && (src_pos.1 - dst_pos.1).abs() < 1.0 {
        let lift = 42.0 + parallel_idx as f32 * 16.0;
        let from = (src_pos.0 + NODE_W * 0.65, src_pos.1);
        let to = (src_pos.0 + NODE_W, src_pos.1 + NODE_H * 0.38);
        return (
            from,
            to,
            (from.0 + 18.0, from.1 - lift),
            (to.0 + lift, to.1 - 16.0),
        );
    }

    let src_cx = src_pos.0 + NODE_W * 0.5;
    let dst_cx = dst_pos.0 + NODE_W * 0.5;
    let same_col = (dst_cx - src_cx).abs() < NODE_W * 0.65;

    if same_col {
        let from = (src_pos.0 + NODE_W, src_pos.1 + NODE_H * 0.5 + spread * 0.4);
        let to = (dst_pos.0 + NODE_W, dst_pos.1 + NODE_H * 0.5 + spread * 0.4);
        let arc_out = 58.0 + spread.abs();
        (
            from,
            to,
            (from.0 + arc_out, from.1),
            (to.0 + arc_out, to.1),
        )
    } else if dst_cx >= src_cx {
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
pub(super) fn cubic_bezier_eval(
    p0: WorldPoint,
    c1: WorldPoint,
    c2: WorldPoint,
    p1: WorldPoint,
    t: f32,
) -> WorldPoint {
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

pub(super) fn edge_stroke_color(spec: &PaintEdgeSpec, pal: &DesktopPalette) -> Hsla {
    if spec.on_path {
        return pal.success;
    }
    if spec.selected {
        return pal.accent;
    }
    let (base_fg, _) = link_state_colors(spec.state, pal);
    if spec.dimmed {
        base_fg.opacity(0.20)
    } else if spec.highlighted {
        base_fg
    } else {
        base_fg.opacity(0.84)
    }
}
