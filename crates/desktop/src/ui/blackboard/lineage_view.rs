//! Pure-Rust GPUI Causal Lineage Explorer (`DAG` sub-view):
//! - Layered interactive causal columns (`Facts` → `Attempts` → `Deliverables`) with
//!   click-to-highlight upstream (`from_facts` / `reopened_by`) and downstream edges
//! - Live causal trail strip showing connected edge relations for the selected node
//! - One-click `Export DAG HTML` action reusing `m04_state_blackboard::export_dag_html`.

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_plugins::m04_state_blackboard::{BlackboardDagEdge, BlackboardDagNode};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, BlackboardSnapshot, BlackboardUiState};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

use super::{render_soft_pill, render_subtab_empty_card, render_truncation_footer};

pub(super) fn render_lineage_view(
    app_state: &Entity<AppState>,
    snapshot: &BlackboardSnapshot,
    ui: &BlackboardUiState,
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let visible_nodes = snapshot.lineage_nodes();
    if visible_nodes.is_empty() {
        return render_subtab_empty_card(
            LucideIcon::GitFork,
            tr(locale, "No causal lineage graph yet", "暂无因果脉络图谱"),
            tr(
                locale,
                "As facts, attempts, deliverables, and intent claims link via from_facts or reopens, their causal flow appears here and can be exported as an interactive HTML DAG.",
                "当事实、尝试记录与交付物通过 from_facts / reopens 建立因果关联后，可在此交互式追踪上下游脉络，并导出独立 HTML 因果图。",
            ),
            palette,
        );
    }

    let selected_id = ui
        .selected_lineage_node_id
        .as_deref()
        .filter(|sel| visible_nodes.iter().any(|n| n.id == *sel));
    let (connected_ids, active_edges) = compute_connected_lineage(selected_id, &snapshot.dag_edges);

    let mut fact_nodes: Vec<&BlackboardDagNode> = Vec::new();
    let mut attempt_nodes: Vec<&BlackboardDagNode> = Vec::new();
    let mut deliv_nodes: Vec<&BlackboardDagNode> = Vec::new();
    let mut other_nodes: Vec<&BlackboardDagNode> = Vec::new();

    for node in &visible_nodes {
        match node.node_type.as_str() {
            "fact" | "finding" | "hint" | "entry" => fact_nodes.push(node),
            "attempt" => attempt_nodes.push(node),
            "deliverable" => deliv_nodes.push(node),
            _ => other_nodes.push(node),
        }
    }

    let st_export = app_state.clone();
    let st_clear = app_state.clone();

    let col_facts = render_lineage_column(
        app_state,
        tr(locale, "1 · Facts & state", "1 · 事实与状态"),
        LucideIcon::Database,
        palette.accent,
        &fact_nodes,
        selected_id,
        &connected_ids,
        locale,
        palette,
    );
    let col_attempts = render_lineage_column(
        app_state,
        tr(locale, "2 · Attempts", "2 · 尝试记录"),
        LucideIcon::Shield,
        palette.warning,
        &attempt_nodes,
        selected_id,
        &connected_ids,
        locale,
        palette,
    );
    let col_delivs = render_lineage_column(
        app_state,
        tr(locale, "3 · Deliverables", "3 · 交付物"),
        LucideIcon::CircleCheck,
        palette.success,
        &deliv_nodes,
        selected_id,
        &connected_ids,
        locale,
        palette,
    );

    v_flex()
        .id("bb-lineage-view")
        .test_support()
        .w_full()
        .gap_3()
        // Header stats + Export HTML CTA
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .p_2p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::GitFork)
                                .size(palette.icon(13.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => format!(
                                        "{} nodes · {} edges",
                                        visible_nodes.len(),
                                        snapshot.dag_edges.len()
                                    ),
                                    Locale::ZhCn => format!(
                                        "{} 个节点 · {} 条因果边",
                                        visible_nodes.len(),
                                        snapshot.dag_edges.len()
                                    ),
                                }),
                        )
                        .when(selected_id.is_some(), |r| {
                            r.child(
                                action_button(
                                    "bb-lineage-clear-sel",
                                    tr(locale, "Clear focus", "取消聚焦"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_clear.update(cx, |s, cx| {
                                        s.store.blackboard_ui.selected_lineage_node_id = None;
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                .child(
                    action_button(
                        "bb-lineage-export-html",
                        tr(locale, "Export DAG HTML", "导出 DAG HTML"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Globe))
                    .on_click(move |_, _, cx| {
                        st_export.update(cx, |s, cx| {
                            s.store.export_blackboard_dag_and_open(true);
                            cx.notify();
                        });
                    }),
                ),
        )
        // Active causal edges trail strip (when a node is selected or edges exist)
        .when(!active_edges.is_empty(), |col| {
            let total_edges = if selected_id.is_some() {
                active_edges.len()
            } else {
                snapshot.dag_edges.len()
            };
            col.child(render_edge_trail_strip(
                &active_edges,
                total_edges,
                selected_id.is_some(),
                locale,
                palette,
            ))
        })
        // Responsive 3-column flow (wide) OR stacked tiers (narrow dock)
        .child(if expanded_wide {
            h_flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(div().flex_1().min_w_0().child(col_facts))
                .child(div().flex_1().min_w_0().child(col_attempts))
                .child(div().flex_1().min_w_0().child(col_delivs))
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_3()
                .when(!fact_nodes.is_empty(), |c| c.child(col_facts))
                .when(!attempt_nodes.is_empty(), |c| c.child(col_attempts))
                .when(!deliv_nodes.is_empty(), |c| c.child(col_delivs))
                .into_any_element()
        })
        // Remaining intent/other nodes if present
        .when(!other_nodes.is_empty(), |col| {
            col.child(render_lineage_column(
                app_state,
                tr(locale, "Intent locks & other", "意图租约及其他"),
                LucideIcon::Lock,
                palette.purple,
                &other_nodes,
                selected_id,
                &connected_ids,
                locale,
                palette,
            ))
        })
        .into_any_element()
}

fn compute_connected_lineage<'a>(
    selected_id: Option<&str>,
    edges: &'a [BlackboardDagEdge],
) -> (HashSet<String>, Vec<&'a BlackboardDagEdge>) {
    let mut connected = HashSet::new();
    let Some(sel) = selected_id else {
        return (connected, edges.iter().take(12).collect());
    };
    connected.insert(sel.to_owned());

    // Multi-hop BFS both upstream and downstream so full kill-chain / evidence lineage lights up.
    let mut changed = true;
    while changed {
        changed = false;
        for e in edges {
            if connected.contains(&e.from) && connected.insert(e.to.clone()) {
                changed = true;
            }
            if connected.contains(&e.to) && connected.insert(e.from.clone()) {
                changed = true;
            }
        }
    }

    let active_edges: Vec<&BlackboardDagEdge> = edges
        .iter()
        .filter(|e| connected.contains(&e.from) && connected.contains(&e.to))
        .collect();
    (connected, active_edges)
}

fn render_edge_trail_strip(
    edges: &[&BlackboardDagEdge],
    total_edges: usize,
    is_filtered: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let shown = edges.len().min(8);
    v_flex()
        .w_full()
        .p_2p5()
        .gap_1p5()
        .rounded_lg()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(if is_filtered {
            palette.border_focus.opacity(0.45)
        } else {
            palette.border_subtle
        })
        .child(
            div()
                .text_size(palette.fonts.micro)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_muted)
                .child(if is_filtered {
                    tr(locale, "Focused causal path", "聚焦因果链路")
                } else {
                    tr(locale, "Causal relations", "因果关系预览")
                }),
        )
        .children(edges.iter().take(8).map(|edge| {
            let (rel_fg, rel_bg) = match edge.relation.as_str() {
                "reopens" => (palette.purple, palette.purple_soft),
                "supports" | "from_fact" | "derived_from" => (palette.accent, palette.accent_soft),
                _ => (palette.success, palette.success_soft),
            };
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(edge.from.clone()),
                )
                .child(render_soft_pill(
                    edge.relation.clone(),
                    rel_bg,
                    rel_fg,
                    rel_fg.opacity(0.26),
                    palette,
                ))
                .child(
                    Icon::new(LucideIcon::ArrowRight)
                        .size(palette.icon(10.5))
                        .text_color(palette.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(edge.to.clone()),
                )
        }))
        .when(total_edges > shown, |col| {
            col.child(render_truncation_footer(shown, total_edges, locale, palette))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_lineage_column(
    app_state: &Entity<AppState>,
    title: &str,
    icon: LucideIcon,
    accent: Hsla,
    nodes: &[&BlackboardDagNode],
    selected_id: Option<&str>,
    connected_ids: &HashSet<String>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(Icon::new(icon).size(palette.icon(13.0)).text_color(accent))
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title.to_owned()),
                        ),
                )
                .child(
                    div()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(format!("{}", nodes.len())),
                ),
        )
        .when(nodes.is_empty(), |col| {
            col.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(palette.bg_surface.opacity(0.6))
                    .border_1()
                    .border_color(palette.border_subtle)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(tr(locale, "None", "暂无")),
            )
        })
        .children(nodes.iter().take(24).map(|node| {
            let is_selected = selected_id == Some(node.id.as_str());
            let is_connected = selected_id.is_none() || connected_ids.contains(&node.id);
            let st_sel = app_state.clone();
            let node_id = node.id.clone();
            let st_ev = app_state.clone();
            let ev_id = node.evidence_event_id.clone();

            v_flex()
                .id(ElementId::Name(format!("bb-dag-node-{}", node.id).into()))
                .test_support()
                .cursor_pointer()
                .w_full()
                .p_2p5()
                .gap_1()
                .rounded_lg()
                .bg(if is_selected {
                    palette.accent_soft
                } else {
                    palette.bg_surface
                })
                .border_1()
                .border_color(if is_selected {
                    palette.border_focus
                } else if selected_id.is_some() && is_connected {
                    accent.opacity(0.55)
                } else {
                    palette.border_subtle
                })
                .when(!is_connected, |c| c.opacity(0.4))
                .on_click(move |_, _, cx| {
                    st_sel.update(cx, |s, cx| {
                        if s.store.blackboard_ui.selected_lineage_node_id.as_deref()
                            == Some(node_id.as_str())
                        {
                            s.store.blackboard_ui.selected_lineage_node_id = None;
                        } else {
                            s.store.blackboard_ui.selected_lineage_node_id =
                                Some(node_id.clone());
                        }
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(node.label.clone()),
                        )
                        .when_some(node.status.as_deref(), |row, st_lbl| {
                            row.child(render_soft_pill(
                                st_lbl.to_owned(),
                                palette.bg_surface_elevated,
                                accent,
                                accent.opacity(0.26),
                                palette,
                            ))
                        }),
                )
                .when(!node.summary.trim().is_empty(), |card| {
                    let clean_summary = serde_json::from_str::<serde_json::Value>(&node.summary)
                        .map(|v| {
                            crate::state::blackboard::format_blackboard_value_preview(&v, 110)
                        })
                        .unwrap_or_else(|_| node.summary.clone());
                    card.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(clean_summary),
                    )
                })
                .when_some(ev_id.filter(|s| !s.is_empty()), |card, eid| {
                    let short_ev: String = eid.chars().take(10).collect();
                    card.child(
                        h_flex().pt_0p5().justify_end().child(
                            div()
                                .id(ElementId::Name(
                                    format!("bb-dag-ev-{}", node.id).into(),
                                ))
                                .cursor_pointer()
                                .px_1p5()
                                .py(px(1.5))
                                .rounded_sm()
                                .bg(palette.bg_surface_elevated)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.accent)
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    st_ev.update(cx, |s, cx| {
                                        s.store.jump_to_event_from_blackboard(&eid);
                                        cx.notify();
                                    });
                                })
                                .child(format!("{} {short_ev} →", tr(locale, "Event", "证据"))),
                        ),
                    )
                })
        }))
        .when(nodes.len() > 24, |col| {
            col.child(render_truncation_footer(24, nodes.len(), locale, palette))
        })
        .into_any_element()
}
