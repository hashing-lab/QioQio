//! Pure-Rust GPUI interactive 2D Vector Topology Canvas & Coverage Matrix view inside
//! `PrimaryMode::Assets`.

mod canvas;
mod layout;
mod matrix;

use std::collections::HashSet;

use gpui_kit::FontWeight;
use qioqio_assets::{AssetLink, LinkState};

use super::super::*;
use super::badge_pill;
use crate::state::AssetGraphSubView;
pub(super) use layout::link_state_label;
use layout::link_state_colors;

fn render_selected_edge_inspector(
    app_state: &Entity<AppState>,
    edge: AssetLink,
    src_title: String,
    dst_title: String,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let (state_fg, state_bg) = link_state_colors(edge.state, &pal);
    let st_src = app_state.clone();
    let st_dst = app_state.clone();
    let st_del = app_state.clone();
    let st_close = app_state.clone();
    let src_id = edge.src_id.clone();
    let dst_id = edge.dst_id.clone();
    let del_id = edge.id.clone();

    v_flex()
        .id("assets-graph-edge-inspector")
        .w_full()
        .px_2p5()
        .py_1p5()
        .gap_1()
        .rounded_lg()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.accent.opacity(0.45))
        // Row 1: Endpoint chain + note + close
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
                        .overflow_hidden()
                        .child(
                            div()
                                .id("assets-edge-insp-src")
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_size(pal.fonts.xs)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.accent)
                                .on_click(move |_, _, cx| {
                                    let id = src_id.clone();
                                    st_src.update(cx, |s, cx| {
                                        s.store.select_asset(Some(id));
                                        cx.notify();
                                    });
                                })
                                .child(src_title),
                        )
                        .child(badge_pill(&edge.rel, pal.text_primary, pal.bg_canvas, &pal))
                        .child(
                            Icon::new(LucideIcon::ArrowRight)
                                .size(pal.icon(11.0))
                                .text_color(pal.text_muted),
                        )
                        .child(
                            div()
                                .id("assets-edge-insp-dst")
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_size(pal.fonts.xs)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.accent)
                                .on_click(move |_, _, cx| {
                                    let id = dst_id.clone();
                                    st_dst.update(cx, |s, cx| {
                                        s.store.select_asset(Some(id));
                                        cx.notify();
                                    });
                                })
                                .child(dst_title),
                        )
                        .child(badge_pill(
                            link_state_label(edge.state, locale),
                            state_fg,
                            state_bg,
                            &pal,
                        ))
                        .when(!edge.note.trim().is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .truncate()
                                    .child(edge.note.clone()),
                            )
                        }),
                )
                .child(
                    icon_button(
                        "assets-edge-insp-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.store.assets.graph_selected_link_id = None;
                            cx.notify();
                        });
                    }),
                ),
        )
        // Row 2: One-click state toggles + Unlink
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_wrap()
                        .children(
                            [
                                LinkState::Verified,
                                LinkState::Discovered,
                                LinkState::Untested,
                                LinkState::Failed,
                                LinkState::Obsolete,
                            ]
                            .into_iter()
                            .map(|next_st| {
                                let active = edge.state == next_st;
                                let st_upd = app_state.clone();
                                let lid = edge.id.clone();
                                action_button(
                                    ElementId::Name(
                                        format!("assets-edge-state-{}", next_st.as_str()).into(),
                                    ),
                                    link_state_label(next_st, locale),
                                    if active {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let id = lid.clone();
                                    st_upd.update(cx, |s, cx| {
                                        let _ = s.store.update_asset_link_state(&id, next_st);
                                        cx.notify();
                                    });
                                })
                            }),
                        ),
                )
                .child(
                    action_button(
                        "assets-edge-insp-delete",
                        tr(locale, "Unlink", "删除关联"),
                        ControlTone::Danger,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let id = del_id.clone();
                        st_del.update(cx, |s, cx| {
                            let _ = s.store.delete_asset_link(&id);
                            cx.notify();
                        });
                    }),
                ),
        )
        .test_support()
        .into_any_element()
}

pub(super) fn render_assets_graph_view(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let (
        locale,
        subview,
        selected_id,
        path_source_id,
        graph,
        matrix,
        path_res,
        selected_edge_info,
        pinned_source_title,
    ) = {
        let store = &app_state.read(cx).store;
        let assets_state = &store.assets;
        let graph = assets_state.graph_snapshot.clone().unwrap_or_default();
        let selected_edge_info = assets_state
            .graph_selected_link_id
            .as_deref()
            .and_then(|lid| graph.edges.iter().find(|e| e.id == lid).cloned())
            .map(|edge| {
                let s_title = store
                    .asset_title_by_id(&edge.src_id)
                    .unwrap_or_else(|| edge.src_id.clone());
                let d_title = store
                    .asset_title_by_id(&edge.dst_id)
                    .unwrap_or_else(|| edge.dst_id.clone());
                (edge, s_title, d_title)
            });
        let pinned_source_title = assets_state
            .path_source_id
            .as_deref()
            .and_then(|id| store.asset_title_by_id(id));
        (
            store.active_locale(),
            assets_state.graph_subview,
            assets_state.selected_asset_id.clone(),
            assets_state.path_source_id.clone(),
            graph,
            assets_state.matrix_snapshot.clone().unwrap_or_default(),
            assets_state.path_result.clone(),
            selected_edge_info,
            pinned_source_title,
        )
    };

    let subview_idx = match subview {
        AssetGraphSubView::Topology => 0,
        AssetGraphSubView::Matrix => 1,
    };

    if graph.nodes.is_empty() {
        let has_active_filter = {
            let a = &app_state.read(cx).store.assets;
            a.kind_filter.is_some()
                || !a.search_query.trim().is_empty()
                || a.graph_state_filter.is_some()
                || a.graph_rel_filter.is_some()
        };
        let st_reset = app_state.clone();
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
                Icon::new(if has_active_filter {
                    LucideIcon::Search
                } else {
                    LucideIcon::GitFork
                })
                .size(pal.icon(28.0))
                .text_color(pal.text_muted),
            )
            .child(
                div()
                    .text_size(pal.fonts.sm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_primary)
                    .child(if has_active_filter {
                        tr(locale, "No matching graph nodes", "当前筛选条件下无匹配的图谱节点")
                    } else {
                        tr(locale, "No asset graph nodes yet", "当前作用域暂无资产图谱节点")
                    }),
            )
            .child(
                div()
                    .text_size(pal.fonts.xs)
                    .text_color(pal.text_muted)
                    .child(if has_active_filter {
                        tr(
                            locale,
                            "Clear the active search, kind, state, or relation filters to view all nodes.",
                            "请清除当前的搜索、类型、状态或关系筛选以查看全部节点。",
                        )
                    } else {
                        tr(
                            locale,
                            "Create assets via '+ New', link them in the detail drawer, or let agents write via asset_write.",
                            "点击“+ 新建”创建实体/笔记并在详情抽屉中建立关联，或由 Agent 通过 asset_write 写入。",
                        )
                    }),
            )
            .when(has_active_filter, |col| {
                col.child(
                    action_button(
                        "assets-graph-empty-reset-filters",
                        tr(locale, "Reset Filters", "重置筛选"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_reset.update(cx, |s, cx| {
                            s.store.set_assets_kind_filter(None);
                            s.store.set_assets_search_query("");
                            s.store.set_assets_graph_state_filter(None);
                            s.store.set_assets_graph_rel_filter(None);
                            s.store.assets.search_sync_gen =
                                s.store.assets.search_sync_gen.wrapping_add(1);
                            cx.notify();
                        });
                    }),
                )
            })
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

    let st_focus = app_state.clone();
    let focus_target = selected_id.clone();
    let focus_scope = app_state.read(cx).store.assets.scope;
    let st_subview = app_state.clone();
    let st_pin = app_state.clone();
    let st_clear = app_state.clone();
    let pin_target = selected_id.clone();

    let body = match subview {
        AssetGraphSubView::Topology => canvas::render_topology_canvas(
            app_state,
            &graph,
            &path_node_ids,
            &path_edge_ids,
            path_dst_id.as_deref(),
            palette,
            window,
            cx,
        ),
        AssetGraphSubView::Matrix => {
            matrix::render_coverage_matrix(app_state, &graph, &matrix, palette, cx)
        }
    };

    let show_pin_hint = path_source_id.is_some()
        && (selected_id.is_none() || selected_id == path_source_id)
        && path_res.as_ref().is_none_or(|p| p.steps.is_empty());

    v_flex()
        .id("assets-graph-root")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .px_4()
        .py_2()
        .gap_1p5()
        // Single-line compact summary + Topology/Matrix toggle + Shortest-Path controls
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .overflow_hidden()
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
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .px_2()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child(format!(
                                    "{} {} · {} {} ({}✓{}?{}✗)",
                                    graph.nodes.len(),
                                    tr(locale, "nodes", "节点"),
                                    graph.edges.len(),
                                    tr(locale, "edges", "关系"),
                                    graph.summary.verified,
                                    graph.summary.untested,
                                    graph.summary.failed,
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                "assets-graph-focus-node",
                                tr(locale, "Focus Subgraph", "聚焦子图"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::GitFork))
                            .disabled(focus_target.is_none())
                            .on_click(move |_, _, cx| {
                                if let Some(id) = focus_target.clone() {
                                    st_focus.update(cx, |s, cx| {
                                        s.store.set_assets_focus_root(focus_scope, id);
                                        cx.notify();
                                    });
                                }
                            }),
                        )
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
        // Optional inline Edge Inspector bar when an edge midpoint pill is clicked
        .when_some(selected_edge_info, |col, (edge, src_t, dst_t)| {
            col.child(render_selected_edge_inspector(
                app_state, edge, src_t, dst_t, locale, palette,
            ))
        })
        // Optional guidance banner when a source node is pinned awaiting a destination click
        .when(show_pin_hint, |col| {
            let src_name = pinned_source_title
                .as_deref()
                .or(path_source_id.as_deref())
                .unwrap_or("source");
            col.child(
                div()
                    .id("assets-graph-pin-hint")
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
                    .text_size(pal.fonts.xs)
                    .text_color(pal.accent)
                    .child(match locale {
                        Locale::ZhCn => {
                            format!("已锁定起点「{src_name}」— 点击任意其他节点即可计算最短有向路径。")
                        }
                        Locale::EnUs => {
                            format!("Source pinned: {src_name} — click any other node to trace shortest directed path.")
                        }
                    }),
            )
        })
        // Optional shortest-path highlight banner
        .when_some(path_res.filter(|p| !p.steps.is_empty() || !p.found), |col, path| {
            let chain_text = if path.found {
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
            } else {
                tr(
                    locale,
                    "No directed path found from pinned source to selected node under active filters.",
                    "当前筛选条件下，从已锁定起点到选中节点暂未找到可达有向路径。",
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
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(fg.opacity(0.4))
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.micro)
                    .text_color(fg)
                    .truncate()
                    .tooltip({
                        let full = chain_text.clone();
                        move |window, cx| Tooltip::new(full.clone()).build(window, cx)
                    })
                    .child(chain_text)
                    .test_support(),
            )
        })
        .child(body)
        .test_support()
        .into_any_element()
}
