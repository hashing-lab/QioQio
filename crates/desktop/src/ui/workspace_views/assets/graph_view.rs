//! Pure-Rust GPUI native Asset Topology Graph & Coverage Matrix view inside `PrimaryMode::Assets`.
//!
//! Renders topological depth layers (`L0`, `L1`, `L2`, ...), interactive node selection,
//! shortest-path highlighting (`AssetStore::shortest_path`), directed relation lanes,
//! and the `AssetLink` coverage matrix (including uncovered pairs).

use std::collections::{BTreeMap, HashSet};

use gpui_kit::{FontWeight, Hsla};
use qioqio_assets::{AssetGraphNode, LinkState, Sensitivity};

use super::super::*;
use super::{badge_pill, kind_icon, kind_label};
use crate::state::AssetGraphSubView;

fn link_state_colors(state: LinkState, pal: &DesktopPalette) -> (Hsla, Hsla) {
    match state {
        LinkState::Verified => (pal.success, pal.success_soft),
        LinkState::Failed => (pal.danger, pal.danger_soft),
        LinkState::Untested => (pal.warning, pal.warning_soft),
        LinkState::Discovered => (pal.accent, pal.accent_soft),
        LinkState::Obsolete => (pal.text_muted, pal.bg_canvas),
    }
}

fn render_node_card(
    app_state: &Entity<AppState>,
    node: &AssetGraphNode,
    selected: bool,
    is_path_source: bool,
    on_path: bool,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let node_id = node.id.clone();
    let st_click = app_state.clone();
    let border_col = if selected || is_path_source {
        pal.accent
    } else if on_path {
        pal.success
    } else {
        pal.border_subtle
    };
    let bg_col = if selected {
        pal.bg_row_active
    } else if on_path {
        pal.success_soft
    } else {
        pal.bg_surface
    };

    v_flex()
        .id(ElementId::Name(format!("asset-graph-node-{}", node.id).into()))
        .w_full()
        .p_2p5()
        .gap_1p5()
        .rounded_lg()
        .cursor_pointer()
        .bg(bg_col)
        .border_1()
        .border_color(border_col)
        .hover(|s| s.border_color(pal.accent))
        .on_click(move |_, _, cx| {
            let id = node_id.clone();
            st_click.update(cx, |s, cx| {
                s.store.select_asset(Some(id));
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
                                .text_color(if selected { pal.accent } else { pal.text_secondary }),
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
                        .child(kind_label(node.kind, locale)),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .when(is_path_source, |row| {
                            row.child(badge_pill(
                                tr(locale, "SRC", "起点"),
                                pal.accent,
                                pal.accent_soft,
                                pal,
                            ))
                        })
                        .child(badge_pill(
                            &format!("in:{} out:{}", node.in_degree, node.out_degree),
                            pal.text_secondary,
                            pal.bg_canvas,
                            pal,
                        )),
                ),
        )
        .test_support()
        .into_any_element()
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

    let subview_idx = match subview {
        AssetGraphSubView::Topology => 0,
        AssetGraphSubView::Matrix => 1,
    };

    let st_subview = app_state.clone();
    let st_pin = app_state.clone();
    let st_clear = app_state.clone();
    let pin_target = selected_id.clone();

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

    let title_by_id: BTreeMap<String, String> = graph
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.title.clone()))
        .collect();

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

    // Group nodes into topological depth layers.
    let mut layers: BTreeMap<usize, Vec<&AssetGraphNode>> = BTreeMap::new();
    for node in &graph.nodes {
        layers.entry(node.depth).or_default().push(node);
    }

    let body: AnyElement = match subview {
        AssetGraphSubView::Topology => v_flex()
            .id("assets-graph-topology")
            .w_full()
            .gap_4()
            // Horizontal topological layers
            .child(
                div()
                    .w_full()
                    .overflow_x_scrollbar()
                    .child(
                        h_flex()
                            .items_start()
                            .gap_3()
                            .pb_2()
                            .children(layers.into_iter().map(|(depth, layer_nodes)| {
                                v_flex()
                                    .id(ElementId::Name(format!("asset-graph-layer-{depth}").into()))
                                    .w(px(236.0))
                                    .flex_shrink_0()
                                    .p_2p5()
                                    .gap_2()
                                    .rounded_lg()
                                    .bg(pal.bg_canvas)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .font_family(pal.mono_font_family)
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_secondary)
                                                    .child(format!(
                                                        "{} L{depth}",
                                                        tr(locale, "Layer", "层级")
                                                    )),
                                            )
                                            .child(badge_pill(
                                                &layer_nodes.len().to_string(),
                                                pal.text_muted,
                                                pal.bg_surface,
                                                &pal,
                                            )),
                                    )
                                    .children(layer_nodes.into_iter().map(|node| {
                                        render_node_card(
                                            app_state,
                                            node,
                                            selected_id.as_deref() == Some(node.id.as_str()),
                                            path_source_id.as_deref() == Some(node.id.as_str()),
                                            path_node_ids.contains(&node.id),
                                            locale,
                                            &pal,
                                        )
                                    }))
                            })),
                    ),
            )
            // Directed edge lanes
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_secondary)
                            .child(format!(
                                "{} ({})",
                                tr(locale, "Directed Relations", "有向关系边"),
                                graph.edges.len()
                            )),
                    )
                    .when(graph.edges.is_empty(), |col| {
                        col.child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_muted)
                                .child(tr(
                                    locale,
                                    "No AssetLinks recorded between these assets yet.",
                                    "这些资产之间暂未建立关联边。",
                                )),
                        )
                    })
                    .children(graph.edges.iter().map(|edge| {
                        let src_title = title_by_id
                            .get(&edge.src_id)
                            .cloned()
                            .unwrap_or_else(|| edge.src_id.clone());
                        let dst_title = title_by_id
                            .get(&edge.dst_id)
                            .cloned()
                            .unwrap_or_else(|| edge.dst_id.clone());
                        let (fg, bg) = link_state_colors(edge.state, &pal);
                        let on_path = path_edge_ids.contains(&edge.id);
                        let src_click = edge.src_id.clone();
                        let dst_click = edge.dst_id.clone();
                        let st_src = app_state.clone();
                        let st_dst = app_state.clone();

                        h_flex()
                            .id(ElementId::Name(format!("asset-graph-edge-{}", edge.id).into()))
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .rounded_md()
                            .bg(if on_path { pal.success_soft } else { pal.bg_surface })
                            .border_1()
                            .border_color(if on_path { pal.success } else { pal.border_subtle })
                            .child(
                                div()
                                    .id(ElementId::Name(format!("asset-edge-src-{}", edge.id).into()))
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
                                    .child(src_title),
                            )
                            .child(
                                Icon::new(LucideIcon::ArrowRight)
                                    .size(pal.icon(12.0))
                                    .text_color(pal.text_muted),
                            )
                            .child(badge_pill(&edge.rel, pal.text_primary, pal.bg_canvas, &pal))
                            .child(badge_pill(edge.state.as_str(), fg, bg, &pal))
                            .child(
                                Icon::new(LucideIcon::ArrowRight)
                                    .size(pal.icon(12.0))
                                    .text_color(pal.text_muted),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(format!("asset-edge-dst-{}", edge.id).into()))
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
                                    .child(dst_title),
                            )
                            .when(!edge.note.trim().is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(120.0))
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .truncate()
                                        .child(edge.note.clone()),
                                )
                            })
                    })),
            )
            .test_support()
            .into_any_element(),
        AssetGraphSubView::Matrix => v_flex()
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
                            .child(badge_pill(&row.rel, pal.text_primary, pal.bg_canvas, &pal))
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
                                    tr(locale, "Uncovered Candidate Pairs", "尚未覆盖的候选组合"),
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
            .test_support()
            .into_any_element(),
    };

    div()
        .id("assets-graph-scroll")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .p_5()
        .child(
            v_flex()
                .id("assets-graph-root")
                .w_full()
                .gap_3()
                // Summary & path controls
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
                                            label: AssetGraphSubView::Topology
                                                .label_for(locale)
                                                .into(),
                                            icon: Some(LucideIcon::GitFork),
                                        },
                                        SegmentedOption {
                                            id: "assets-graph-subview-matrix".into(),
                                            label: AssetGraphSubView::Matrix
                                                .label_for(locale)
                                                .into(),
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
                .test_support(),
        )
        .into_any_element()
}
