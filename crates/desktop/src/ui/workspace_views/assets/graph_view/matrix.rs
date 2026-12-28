//! Interactive Asset Coverage Matrix subview inside `PrimaryMode::Assets` Graph mode.
//!
//! Filters rows and uncovered candidate pairs by active search/state/relation filters,
//! exposes one-click link state updates & unlink controls, and lets users create links
//! directly from uncovered candidate pairs.

use gpui_kit::FontWeight;
use qioqio_assets::{AssetGraphResult, AssetMatrixResult, LinkState};

use super::layout::{link_state_colors, link_state_label};
use crate::i18n::tr;
use crate::ui::workspace_views::assets::badge_pill;
use crate::ui::workspace_views::*;

pub(super) fn render_coverage_matrix(
    app_state: &Entity<AppState>,
    graph: &AssetGraphResult,
    matrix: &AssetMatrixResult,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let query_lower = store.assets.search_query.trim().to_ascii_lowercase();
    let state_filter = store.assets.graph_state_filter;
    let rel_filter = store.assets.graph_rel_filter.clone();

    let filtered_rows: Vec<_> = matrix
        .rows
        .iter()
        .filter(|row| {
            if let Some(st) = state_filter
                && row.state != st
            {
                return false;
            }
            if let Some(rf) = rel_filter.as_deref()
                && row.rel != rf
            {
                return false;
            }
            if !query_lower.is_empty() {
                let hay = format!(
                    "{} {} {} {}",
                    row.src_title, row.dst_title, row.rel, row.note
                )
                .to_ascii_lowercase();
                if !hay.contains(&query_lower) {
                    return false;
                }
            }
            true
        })
        .collect();

    let filtered_missing: Vec<_> = matrix
        .missing_pairs
        .iter()
        .filter(|pair| {
            if query_lower.is_empty() {
                return true;
            }
            pair.src_title.to_ascii_lowercase().contains(&query_lower)
                || pair.dst_title.to_ascii_lowercase().contains(&query_lower)
                || pair.rel.to_ascii_lowercase().contains(&query_lower)
        })
        .collect();

    let show_all_missing = store.assets.matrix_show_all_missing;
    let total_missing = filtered_missing.len();
    let visible_missing_cap = if show_all_missing {
        total_missing
    } else {
        48.min(total_missing)
    };
    let st_toggle_missing = app_state.clone();

    let has_matrix_filter =
        state_filter.is_some() || rel_filter.is_some() || !query_lower.is_empty();
    let st_matrix_reset = app_state.clone();
    let mut filter_parts: Vec<String> = Vec::new();
    if let Some(st) = state_filter {
        filter_parts.push(link_state_label(st, locale).to_owned());
    }
    if let Some(rf) = rel_filter.as_deref() {
        filter_parts.push(rf.to_owned());
    }
    if !query_lower.is_empty() {
        filter_parts.push(format!("\"{}\"", store.assets.search_query.trim()));
    }

    div()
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
                .when(has_matrix_filter, |col| {
                    col.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .rounded_md()
                            .bg(pal.bg_surface)
                            .border_1()
                            .border_color(pal.border_subtle)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_secondary)
                                    .child(format!(
                                        "{}: {}",
                                        tr(locale, "Active filters", "已启用筛选"),
                                        filter_parts.join(" · ")
                                    )),
                            )
                            .child(
                                action_button(
                                    "assets-matrix-reset-filters",
                                    tr(locale, "Reset", "重置"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_matrix_reset.update(cx, |s, cx| {
                                        s.store.set_assets_search_query("");
                                        s.store.set_assets_graph_state_filter(None);
                                        s.store.set_assets_graph_rel_filter(None);
                                        s.store.assets.search_sync_gen =
                                            s.store.assets.search_sync_gen.wrapping_add(1);
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                })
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
                                    filtered_rows.len()
                                )),
                        )
                        .when(filtered_rows.is_empty(), |col| {
                            col.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(pal.bg_surface)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "No recorded relations match the current filters.",
                                        "当前筛选条件下暂无已记录关系。",
                                    )),
                            )
                        })
                        .children(filtered_rows.into_iter().enumerate().map(|(idx, row)| {
                            let (fg, bg) = link_state_colors(row.state, &pal);
                            let src_click = row.src_id.clone();
                            let dst_click = row.dst_id.clone();
                            let st_src = app_state.clone();
                            let st_dst = app_state.clone();
                            let edge_id = graph
                                .edges
                                .iter()
                                .find(|e| {
                                    e.src_id == row.src_id
                                        && e.dst_id == row.dst_id
                                        && e.rel == row.rel
                                })
                                .map(|e| e.id.clone());

                            h_flex()
                                .id(("asset-matrix-row", idx))
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2()
                                        .flex_wrap()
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
                                        .child(badge_pill(
                                            link_state_label(row.state, locale),
                                            fg,
                                            bg,
                                            &pal,
                                        ))
                                        .when(!row.note.trim().is_empty(), |r| {
                                            r.child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(100.0))
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.text_muted)
                                                    .truncate()
                                                    .child(row.note.clone()),
                                            )
                                        }),
                                )
                                .when_some(edge_id, |r, lid| {
                                    let lid_v = lid.clone();
                                    let lid_f = lid.clone();
                                    let lid_del = lid;
                                    let st_v = app_state.clone();
                                    let st_f = app_state.clone();
                                    let st_del = app_state.clone();
                                    r.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_1()
                                            .when(row.state != LinkState::Verified, |btns| {
                                                btns.child(
                                                    action_button(
                                                        ElementId::Name(
                                                            format!("asset-matrix-verify-{idx}")
                                                                .into(),
                                                        ),
                                                        tr(locale, "Verify", "验证"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        let id = lid_v.clone();
                                                        st_v.update(cx, |s, cx| {
                                                            let _ = s.store.update_asset_link_state(
                                                                &id,
                                                                LinkState::Verified,
                                                            );
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            })
                                            .when(row.state != LinkState::Failed, |btns| {
                                                btns.child(
                                                    action_button(
                                                        ElementId::Name(
                                                            format!("asset-matrix-fail-{idx}")
                                                                .into(),
                                                        ),
                                                        tr(locale, "Fail", "失败"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        let id = lid_f.clone();
                                                        st_f.update(cx, |s, cx| {
                                                            let _ = s.store.update_asset_link_state(
                                                                &id,
                                                                LinkState::Failed,
                                                            );
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            })
                                            .child(
                                                icon_button(
                                                    ElementId::Name(
                                                        format!("asset-matrix-unlink-{idx}").into(),
                                                    ),
                                                    LucideIcon::Trash,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .tooltip(tr(locale, "Remove link", "删除关联"))
                                                .on_click(move |_, _, cx| {
                                                    let id = lid_del.clone();
                                                    st_del.update(cx, |s, cx| {
                                                        let _ = s.store.delete_asset_link(&id);
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    )
                                })
                        })),
                )
                .when(!filtered_missing.is_empty(), |col| {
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
                                        filtered_missing.len()
                                    )),
                            )
                            .children(filtered_missing.into_iter().take(visible_missing_cap).enumerate().map(
                                |(idx, pair)| {
                                    let src_nav = pair.src_id.clone();
                                    let dst_nav = pair.dst_id.clone();
                                    let src_lnk = pair.src_id.clone();
                                    let dst_lnk = pair.dst_id.clone();
                                    let rel_lnk = if pair.rel.trim().is_empty() || pair.rel == "*" {
                                        "relates_to".to_owned()
                                    } else {
                                        pair.rel.clone()
                                    };
                                    let st_s = app_state.clone();
                                    let st_d = app_state.clone();
                                    let st_link = app_state.clone();

                                    h_flex()
                                        .id(("asset-matrix-missing", idx))
                                        .w_full()
                                        .px_3()
                                        .py_1p5()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .rounded_md()
                                        .bg(pal.bg_canvas)
                                        .border_1()
                                        .border_color(pal.border_subtle)
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .gap_2()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .id(("asset-matrix-missing-src", idx))
                                                        .cursor_pointer()
                                                        .text_size(pal.fonts.xs)
                                                        .text_color(pal.accent)
                                                        .on_click(move |_, _, cx| {
                                                            let id = src_nav.clone();
                                                            st_s.update(cx, |s, cx| {
                                                                s.store.select_asset(Some(id));
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(pair.src_title.clone()),
                                                )
                                                .child(
                                                    Icon::new(LucideIcon::ArrowRight)
                                                        .size(pal.icon(11.0))
                                                        .text_color(pal.text_muted),
                                                )
                                                .child(
                                                    div()
                                                        .id(("asset-matrix-missing-dst", idx))
                                                        .cursor_pointer()
                                                        .text_size(pal.fonts.xs)
                                                        .text_color(pal.accent)
                                                        .on_click(move |_, _, cx| {
                                                            let id = dst_nav.clone();
                                                            st_d.update(cx, |s, cx| {
                                                                s.store.select_asset(Some(id));
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(pair.dst_title.clone()),
                                                )
                                                .child(badge_pill(
                                                    tr(locale, "unlinked", "未关联"),
                                                    pal.warning,
                                                    pal.warning_soft,
                                                    &pal,
                                                )),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("assets-matrix-link-{idx}").into(),
                                                ),
                                                tr(locale, "+ Link", "+ 建立关联"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let s_id = src_lnk.clone();
                                                let d_id = dst_lnk.clone();
                                                let r = rel_lnk.clone();
                                                st_link.update(cx, |s, cx| {
                                                    let _ = s.store.upsert_asset_link(
                                                        &s_id,
                                                        &r,
                                                        &d_id,
                                                        LinkState::Untested,
                                                        String::new(),
                                                    );
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                },
                            ))
                            .when(total_missing > 48, |c| {
                                c.child(
                                    h_flex().w_full().pt_1().justify_center().child(
                                        action_button(
                                            "assets-matrix-toggle-all-missing",
                                            if show_all_missing {
                                                tr(locale, "Show fewer", "收起至前 48 条").to_owned()
                                            } else {
                                                match locale {
                                                    Locale::ZhCn => {
                                                        format!("展开全部 {total_missing} 条候选组合")
                                                    }
                                                    Locale::EnUs => {
                                                        format!("Show all {total_missing} pairs")
                                                    }
                                                }
                                            },
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_toggle_missing.update(cx, |s, cx| {
                                                s.store.assets.matrix_show_all_missing =
                                                    !s.store.assets.matrix_show_all_missing;
                                                cx.notify();
                                            });
                                        }),
                                    ),
                                )
                            }),
                    )
                })
                .test_support(),
        )
        .into_any_element()
}
