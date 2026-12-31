//! 2-D `FrontierMatrix` Heatmap & Cybernetic Governance sub-view:
//! - Multi-segment coverage progress bar + summary legend
//! - Interactive pure-GPUI 2-D orthogonal grid (`surface_key × dimension`) with 7 semantic
//!   `FrontierCellState` colors, 3-strike circuit-breaker lock indicator, and inline Cell Inspector
//! - Governance Health Strip: Asset Leases (`Active` vs `Stale`) & Isomorphic Subtree Damping (`0.1x`).

use std::collections::BTreeMap;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_plugins::m14_frontier_ledger::{
    AssetLeaseRecord, AssetStatus, FrontierCell, FrontierCellState, PrefixDampingRecord,
    compute_effective_priority,
};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, BlackboardSnapshot, BlackboardUiState};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

use super::{render_soft_pill, render_subtab_empty_card, render_truncation_footer};

pub(super) fn render_frontier_view(
    app_state: &Entity<AppState>,
    snapshot: &BlackboardSnapshot,
    ui: &BlackboardUiState,
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    if !snapshot.has_frontier_data() {
        return render_subtab_empty_card(
            LucideIcon::Activity,
            tr(locale, "No FrontierMatrix data yet", "暂无攻防覆盖矩阵数据"),
            tr(
                locale,
                "In Cyber or Code Audit scenarios, M04 persists a 2-D (surface × dimension) coverage grid, 3-strike circuit breakers, isomorphic damping, and asset leases here.",
                "在安全评估（Cyber）或代码审计（Code Audit）场景下，M04 会在此展示二维（攻击面 × 维度）覆盖热力矩阵、3-strike 熔断与资产租约状态。",
            ),
            palette,
        );
    }

    let (surfaces, dims) = snapshot.frontier_axes();
    let selected_cell = ui
        .selected_frontier_cell
        .as_ref()
        .and_then(|(s, d)| snapshot.find_frontier_cell(s, d))
        .or_else(|| snapshot.frontier_cells.first());

    v_flex()
        .id("bb-frontier-view")
        .test_support()
        .w_full()
        .gap_3()
        // 1. Multi-segment coverage progress summary card
        .when(snapshot.frontier_summary.total > 0, |col| {
            col.child(render_coverage_summary_card(snapshot, locale, palette))
        })
        // 2. 2-D Orthogonal Heatmap Grid
        .when(!surfaces.is_empty() && !dims.is_empty(), |col| {
            col.child(render_frontier_matrix_grid(
                app_state,
                snapshot,
                &surfaces,
                &dims,
                selected_cell,
                expanded_wide,
                locale,
                palette,
            ))
        })
        // 3. Inline Cell Inspector card for selected cell
        .when_some(selected_cell, |col, cell| {
            col.child(render_cell_inspector(
                app_state,
                cell,
                &snapshot.prefix_damping,
                locale,
                palette,
            ))
        })
        // 4. Cybernetic Governance Health Strip (Assets + Damping)
        .when(
            !snapshot.asset_leases.is_empty() || !snapshot.prefix_damping.is_empty(),
            |col| {
                col.child(render_governance_strip(
                    &snapshot.asset_leases,
                    &snapshot.prefix_damping,
                    expanded_wide,
                    locale,
                    palette,
                ))
            },
        )
        .into_any_element()
}

fn render_coverage_summary_card(
    snapshot: &BlackboardSnapshot,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let s = &snapshot.frontier_summary;
    let total = s.total.max(1) as f32;
    let pct = (s.covered * 100) / s.total.max(1);

    let segments: [(usize, Hsla); 6] = [
        (s.verified, palette.success),
        (s.hard_closed, palette.text_muted),
        (s.scoped_tried, palette.warning),
        (s.in_progress, palette.accent),
        (s.reopen_candidates, palette.purple),
        (s.env_error, palette.danger),
    ];

    v_flex()
        .w_full()
        .p_3()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Coverage Matrix", "二维覆盖率")),
                        )
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.accent)
                                .child(format!("{pct}% ({}/{})", s.covered, s.total)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .when(s.circuit_broken > 0, |r| {
                            r.child(render_soft_pill(
                                match locale {
                                    Locale::EnUs => format!("Breaker {}", s.circuit_broken),
                                    Locale::ZhCn => format!("熔断 {}", s.circuit_broken),
                                },
                                palette.danger_soft,
                                palette.danger,
                                palette.danger.opacity(0.28),
                                palette,
                            ))
                        })
                        .when(s.high_priority_remaining > 0, |r| {
                            r.child(render_soft_pill(
                                match locale {
                                    Locale::EnUs => {
                                        format!("Remaining {}", s.high_priority_remaining)
                                    }
                                    Locale::ZhCn => {
                                        format!("待覆盖 {}", s.high_priority_remaining)
                                    }
                                },
                                palette.accent_soft,
                                palette.accent,
                                palette.accent.opacity(0.24),
                                palette,
                            ))
                        }),
                ),
        )
        // Multi-segment horizontal coverage bar
        .child(
            h_flex()
                .w_full()
                .h(px(6.0))
                .rounded_full()
                .bg(palette.bg_surface_elevated)
                .overflow_hidden()
                .gap(px(1.0))
                .children(segments.into_iter().filter(|(cnt, _)| *cnt > 0).map(
                    |(cnt, color)| {
                        div()
                            .h_full()
                            .w(gpui_kit::relative(cnt as f32 / total))
                            .bg(color)
                    },
                )),
        )
        // Compact semantic legend
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .child(render_legend_dot(
                    tr(locale, "Verified", "已验证"),
                    s.verified,
                    palette.success,
                    palette,
                ))
                .child(render_legend_dot(
                    tr(locale, "Scoped", "范围尝试"),
                    s.scoped_tried,
                    palette.warning,
                    palette,
                ))
                .child(render_legend_dot(
                    tr(locale, "Reopen", "待重开"),
                    s.reopen_candidates,
                    palette.purple,
                    palette,
                ))
                .child(render_legend_dot(
                    tr(locale, "Active", "进行中"),
                    s.in_progress,
                    palette.accent,
                    palette,
                ))
                .child(render_legend_dot(
                    tr(locale, "HardClosed", "硬关闭"),
                    s.hard_closed,
                    palette.text_muted,
                    palette,
                ))
                .child(render_legend_dot(
                    tr(locale, "EnvErr", "环境错误"),
                    s.env_error,
                    palette.danger,
                    palette,
                )),
        )
        .into_any_element()
}

fn render_legend_dot(
    label: &str,
    count: usize,
    color: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .items_center()
        .gap_1()
        .child(div().size(px(7.0)).rounded_full().bg(color))
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(if count > 0 {
                    palette.text_secondary
                } else {
                    palette.text_muted
                })
                .child(format!("{label} {count}")),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_frontier_matrix_grid(
    app_state: &Entity<AppState>,
    snapshot: &BlackboardSnapshot,
    surfaces: &[String],
    dims: &[String],
    selected_cell: Option<&FrontierCell>,
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let surface_col_w = if expanded_wide { px(220.0) } else { px(136.0) };
    let stretch_cols = expanded_wide && dims.len() <= 6;
    let cell_col_w = if expanded_wide { px(116.0) } else { px(82.0) };

    v_flex()
        .w_full()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(
            div()
                .id("bb-frontier-grid-xscroll")
                .w_full()
                .overflow_x_scrollbar()
                .p_3()
                .child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        // Column header row
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_1p5()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .w(surface_col_w)
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_muted)
                                        .child(tr(locale, "Surface \\ Dimension", "攻击面 \\ 维度")),
                                )
                                .children(dims.iter().map(|dim| {
                                    let hdr = div()
                                        .px_1()
                                        .text_center()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(dim.clone());
                                    if stretch_cols {
                                        hdr.flex_1().min_w(cell_col_w)
                                    } else {
                                        hdr.w(cell_col_w).flex_shrink_0()
                                    }
                                })),
                        )
                        // Surface rows
                        .children(surfaces.iter().map(|surface| {
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(surface_col_w)
                                        .flex_shrink_0()
                                        .pr_1()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(surface.clone()),
                                )
                                .children(dims.iter().map(|dim| {
                                    let maybe_cell = snapshot.find_frontier_cell(surface, dim);
                                    let is_selected = selected_cell.is_some_and(|sc| {
                                        sc.surface_key == *surface && sc.dimension == *dim
                                    });
                                    render_matrix_cell_tile(
                                        app_state,
                                        surface,
                                        dim,
                                        maybe_cell,
                                        is_selected,
                                        cell_col_w,
                                        stretch_cols,
                                        locale,
                                        palette,
                                    )
                                }))
                        })),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_matrix_cell_tile(
    app_state: &Entity<AppState>,
    surface: &str,
    dim: &str,
    cell: Option<&FrontierCell>,
    is_selected: bool,
    width: gpui_kit::Pixels,
    stretch: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let Some(cell) = cell else {
        let empty = div()
            .h(px(32.0))
            .rounded_md()
            .bg(palette.bg_sidebar.opacity(0.55))
            .border_1()
            .border_color(palette.border_subtle.opacity(0.6))
            .flex()
            .items_center()
            .justify_center()
            .text_size(palette.fonts.micro)
            .text_color(palette.text_muted.opacity(0.5))
            .child("·");
        return if stretch {
            empty.flex_1().min_w(width).into_any_element()
        } else {
            empty.w(width).flex_shrink_0().into_any_element()
        };
    };

    let (bg, fg, border, icon, short_label): (Hsla, Hsla, Hsla, Option<LucideIcon>, String) =
        match &cell.state {
            FrontierCellState::Verified { .. } => (
                palette.success_soft,
                palette.success,
                palette.success.opacity(0.35),
                Some(LucideIcon::Check),
                tr(locale, "Verified", "已验证").to_owned(),
            ),
            FrontierCellState::HardClosed { .. } => (
                palette.bg_surface_elevated,
                palette.text_muted,
                palette.border,
                Some(LucideIcon::Minus),
                tr(locale, "Closed", "关闭").to_owned(),
            ),
            FrontierCellState::InProgress { .. } => (
                palette.accent_soft,
                palette.accent,
                palette.accent.opacity(0.38),
                Some(LucideIcon::Clock),
                tr(locale, "Run", "进行").to_owned(),
            ),
            FrontierCellState::ScopedTried { attempts, .. } => (
                palette.warning_soft,
                palette.warning,
                palette.warning.opacity(0.35),
                if cell.circuit_broken {
                    Some(LucideIcon::Lock)
                } else {
                    None
                },
                format!("{attempts}×"),
            ),
            FrontierCellState::ReopenCandidate { .. } => (
                palette.purple_soft,
                palette.purple,
                palette.purple.opacity(0.42),
                Some(LucideIcon::RefreshCw),
                tr(locale, "Reopen", "重开").to_owned(),
            ),
            FrontierCellState::EnvError { retries, .. } => (
                palette.danger_soft,
                palette.danger,
                palette.danger.opacity(0.38),
                Some(LucideIcon::TriangleAlert),
                format!("E{retries}"),
            ),
            FrontierCellState::Uncovered => (
                palette.bg_sidebar,
                palette.text_muted,
                palette.border_subtle,
                None,
                "—".to_owned(),
            ),
        };

    let st = app_state.clone();
    let s_key = surface.to_owned();
    let d_key = dim.to_owned();

    let tile = h_flex()
        .id(ElementId::Name(
            format!("bb-cell-{}-{}", cell.cell_key, dim).into(),
        ))
        .test_support()
        .cursor_pointer()
        .h(px(32.0))
        .px_1p5()
        .gap_1()
        .rounded_md()
        .items_center()
        .justify_center()
        .bg(bg)
        .border_1()
        .border_color(if is_selected {
            palette.border_focus
        } else {
            border
        })
        .hover(|s| s.opacity(0.9))
        .on_click(move |_, _, cx| {
            st.update(cx, |s, cx| {
                s.store.blackboard_ui.selected_frontier_cell =
                    Some((s_key.clone(), d_key.clone()));
                cx.notify();
            });
        })
        .when_some(icon, |tile, ic| {
            tile.child(Icon::new(ic).size(palette.icon(11.0)).text_color(fg))
        })
        .child(
            div()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .truncate()
                .child(short_label),
        );
    if stretch {
        tile.flex_1().min_w(width).into_any_element()
    } else {
        tile.w(width).flex_shrink_0().into_any_element()
    }
}

fn render_cell_inspector(
    app_state: &Entity<AppState>,
    cell: &FrontierCell,
    prefix_damping: &[PrefixDampingRecord],
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let (state_desc, ev_id): (String, Option<String>) = match &cell.state {
        FrontierCellState::Verified { evidence_event_id } => (
            tr(locale, "Verified with evidence", "已验证（含证据事件）").to_owned(),
            Some(evidence_event_id.clone()),
        ),
        FrontierCellState::HardClosed { evidence_event_id } => (
            tr(locale, "Hard closed (ruled out)", "硬关闭（已排除）").to_owned(),
            Some(evidence_event_id.clone()),
        ),
        FrontierCellState::InProgress { claimed_by, .. } => (
            match claimed_by.as_deref() {
                Some(owner) => format!("{} · {owner}", tr(locale, "In progress", "进行中")),
                None => tr(locale, "In progress", "进行中").to_owned(),
            },
            None,
        ),
        FrontierCellState::ScopedTried {
            scopes,
            attempts,
            last_event_id,
            ..
        } => {
            let scope_list: Vec<&str> = scopes.iter().map(String::as_str).collect();
            (
                format!(
                    "{} ({attempts}×) · [{}]",
                    tr(locale, "Scoped tried", "限定尝试"),
                    if scope_list.is_empty() {
                        tr(locale, "default", "默认").to_owned()
                    } else {
                        scope_list.join(", ")
                    }
                ),
                Some(last_event_id.clone()),
            )
        }
        FrontierCellState::ReopenCandidate {
            reason,
            prior_scopes,
        } => (
            match locale {
                Locale::EnUs => format!(
                    "Reopen candidate · {reason} (prior: {})",
                    prior_scopes.len()
                ),
                Locale::ZhCn => format!(
                    "待重开 · {reason}（先前范围：{}）",
                    prior_scopes.len()
                ),
            },
            None,
        ),
        FrontierCellState::EnvError {
            retries,
            last_event_id,
        } => (
            match locale {
                Locale::EnUs => format!("Environment error (retries={retries})"),
                Locale::ZhCn => format!("环境异常（重试 {retries} 次）"),
            },
            last_event_id.clone(),
        ),
        FrontierCellState::Uncovered => (tr(locale, "Uncovered", "未覆盖").to_owned(), None),
    };

    let st_ev = app_state.clone();

    v_flex()
        .id("bb-frontier-cell-inspector")
        .test_support()
        .w_full()
        .p_3()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border_focus.opacity(0.5))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(cell.surface_key.clone()),
                        )
                        .child(render_soft_pill(
                            cell.dimension.clone(),
                            palette.accent_soft,
                            palette.accent,
                            palette.accent.opacity(0.28),
                            palette,
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when(cell.circuit_broken, |r| {
                            r.child(render_soft_pill(
                                tr(locale, "3-strike locked", "已熔断"),
                                palette.danger_soft,
                                palette.danger,
                                palette.danger.opacity(0.32),
                                palette,
                            ))
                        })
                        .child({
                            let eff_prio = cell
                                .last_priority_breakdown
                                .as_ref()
                                .map(|b| b.effective_priority)
                                .unwrap_or_else(|| {
                                    let pmap: BTreeMap<String, PrefixDampingRecord> =
                                        prefix_damping
                                            .iter()
                                            .map(|r| (r.path_prefix.clone(), r.clone()))
                                            .collect();
                                    compute_effective_priority(cell, &pmap)
                                });
                            let tier_suffix = cell
                                .priority_tier
                                .map(|t| format!(" · {}", t.as_str()))
                                .unwrap_or_default();
                            render_soft_pill(
                                format!(
                                    "eff={eff_prio:.2} (base={:.2}{tier_suffix})",
                                    cell.base_priority
                                ),
                                palette.bg_surface,
                                palette.text_muted,
                                palette.border_subtle,
                                palette,
                            )
                        }),
                ),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_secondary)
                .child(state_desc),
        )
        .when_some(
            cell.circuit_break_reason
                .as_deref()
                .or(cell.reopen_reason.as_deref())
                .filter(|s| !s.trim().is_empty()),
            |card, detail| {
                card.child(
                    div()
                        .pl_2()
                        .py_0p5()
                        .border_l_2()
                        .border_color(palette.border_subtle)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(detail.to_owned()),
                )
            },
        )
        .when_some(ev_id.filter(|s| !s.is_empty()), |card, eid| {
            let short_ev: String = eid.chars().take(14).collect();
            card.child(
                h_flex().justify_end().child(
                    action_button(
                        "bb-cell-jump-evidence",
                        format!("{} {short_ev}", tr(locale, "Inspect event", "跳转证据事件")),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::GitBranch))
                    .on_click(move |_, _, cx| {
                        st_ev.update(cx, |s, cx| {
                            s.store.jump_to_event_from_blackboard(&eid);
                            cx.notify();
                        });
                    }),
                ),
            )
        })
        .into_any_element()
}

fn render_governance_strip(
    assets: &[AssetLeaseRecord],
    damping: &[PrefixDampingRecord],
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let assets_card = v_flex()
        .w_full()
        .p_2p5()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(LucideIcon::ShieldAlert)
                        .size(palette.icon(13.0))
                        .text_color(palette.accent),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(match locale {
                            Locale::EnUs => format!("Asset leases ({})", assets.len()),
                            Locale::ZhCn => format!("资产租约 ({})", assets.len()),
                        }),
                ),
        )
        .children(assets.iter().take(8).enumerate().map(|(idx, asset)| {
            let active = asset.status == AssetStatus::Active;
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .py_1p5()
                .when(idx > 0, |row| {
                    row.border_t_1().border_color(palette.border_subtle)
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(1.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(render_soft_pill(
                                    asset.kind.clone(),
                                    palette.bg_surface,
                                    palette.text_muted,
                                    palette.border_subtle,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(asset.handle.clone()),
                                ),
                        )
                        .when_some(asset.invalidated_reason.as_deref(), |c, reason| {
                            c.child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.danger)
                                    .truncate()
                                    .child(reason.to_owned()),
                            )
                        }),
                )
                .child(render_soft_pill(
                    if active {
                        tr(locale, "Active", "有效")
                    } else {
                        tr(locale, "Stale", "已失效")
                    },
                    if active {
                        palette.success_soft
                    } else {
                        palette.danger_soft
                    },
                    if active {
                        palette.success
                    } else {
                        palette.danger
                    },
                    if active {
                        palette.success.opacity(0.28)
                    } else {
                        palette.danger.opacity(0.28)
                    },
                    palette,
                ))
        }))
        .when(assets.len() > 8, |col| {
            col.child(render_truncation_footer(8, assets.len(), locale, palette))
        });

    let damping_card = v_flex()
        .w_full()
        .p_2p5()
        .gap_1p5()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(LucideIcon::SlidersHorizontal)
                        .size(palette.icon(13.0))
                        .text_color(palette.warning),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(match locale {
                            Locale::EnUs => format!("Isomorphic damping ({})", damping.len()),
                            Locale::ZhCn => format!("同构子树阻尼 ({})", damping.len()),
                        }),
                ),
        )
        .children(damping.iter().take(8).enumerate().map(|(idx, rec)| {
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .py_1p5()
                .when(idx > 0, |row| {
                    row.border_t_1().border_color(palette.border_subtle)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(rec.path_prefix.clone()),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => {
                                        format!("{} hits", rec.consecutive_identical_count)
                                    }
                                    Locale::ZhCn => {
                                        format!("{} 次命中", rec.consecutive_identical_count)
                                    }
                                }),
                        )
                        .child(render_soft_pill(
                            format!("{:.1}x", rec.weight_multiplier),
                            if rec.damped {
                                palette.warning_soft
                            } else {
                                palette.bg_surface
                            },
                            if rec.damped {
                                palette.warning
                            } else {
                                palette.text_muted
                            },
                            if rec.damped {
                                palette.warning.opacity(0.32)
                            } else {
                                palette.border_subtle
                            },
                            palette,
                        )),
                )
        }))
        .when(damping.len() > 8, |col| {
            col.child(render_truncation_footer(8, damping.len(), locale, palette))
        });

    if expanded_wide && !assets.is_empty() && !damping.is_empty() {
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .child(div().flex_1().min_w_0().child(assets_card))
            .child(div().flex_1().min_w_0().child(damping_card))
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .gap_3()
            .when(!assets.is_empty(), |c| c.child(assets_card))
            .when(!damping.is_empty(), |c| c.child(damping_card))
            .into_any_element()
    }
}
