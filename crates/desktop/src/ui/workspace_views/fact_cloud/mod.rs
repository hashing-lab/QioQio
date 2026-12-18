//! Pure-Rust GPUI native 5-Tab Local Fact Cloud Explorer (`PrimaryMode::FactCloud`).
//!
//! Zero WebView/HTML: reads live local `$QIOQIO_HOME/facts/facts.db` (`QIOQIO_FACTS_DIR`)
//! directly via `qioqio-facts`, supports live search & `[SCOPE DRIFT]` detection,
//! 4-column Facts Board, Surface Path Tree, interactive pan/zoom/node-drag hybrid
//! GPUI `canvas` Relation Graph, Curations & Aliases, Contributor Scorecard + M10
//! Redaction Dry-Run Export, and one-click "Insert into Chat" composer handoff.

mod board_and_tree;
mod curations_and_export;
mod drawer;
mod graph_canvas;

use gpui_kit::component::input::TextareaState;
use gpui_kit::Hsla;

use super::*;
use crate::state::FactCloudTab;

fn render_kpi_pill(
    label: &str,
    value: usize,
    fg: Hsla,
    bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .px_2p5()
        .py_1()
        .gap_1p5()
        .items_center()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.32))
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(format!("{value}")),
        )
        .into_any_element()
}

pub fn render_fact_cloud_explorer_view(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    version_input: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let fc = &store.fact_cloud;
    let active_tab = fc.tab;
    let selected_vault = fc.selected_vault.clone();
    let include_staged = fc.include_staged;
    let store_initialized = fc.store_initialized;
    let facts_dir_disp = fc
        .facts_dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let last_error = fc.last_error.clone();
    let has_detail = fc.selected_detail.is_some();

    let (stats_badge, total_facts, verified_cnt, neg_cnt, staged_cnt, contested_cnt, edges_cnt, vaults) =
        if let Some(snap) = fc.snapshot.as_ref() {
            let st = &snap.stats;
            let ver = st
                .by_verification_status
                .get("verified")
                .copied()
                .unwrap_or(0)
                + st.by_verification_status
                    .get("independently_reproduced")
                    .copied()
                    .unwrap_or(0);
            let neg = st.by_kind.get("negative_finding").copied().unwrap_or(0);
            let stg = st.by_lifecycle.get("staged").copied().unwrap_or(0);
            let mut vs: Vec<(String, usize)> =
                st.by_vault.iter().map(|(k, v)| (k.clone(), *v)).collect();
            vs.sort_by(|a, b| a.0.cmp(&b.0));
            (
                format!("db v{} · ledger #{}", st.db_schema_version, st.ledger_version),
                st.total_facts,
                ver,
                neg,
                stg,
                st.contested_count,
                st.total_edges,
                vs,
            )
        } else {
            (
                tr(locale, "uninitialized", "未初始化").to_owned(),
                0,
                0,
                0,
                0,
                0,
                0,
                Vec::new(),
            )
        };

    let st_back = app_state.clone();
    let st_refresh = app_state.clone();
    let st_staged = app_state.clone();
    let st_reset = app_state.clone();
    let search_for_reset = search_input.clone();
    let version_for_reset = version_input.clone();

    v_flex()
        .id("fact-cloud-explorer-root")
        .flex_1()
        .w_full()
        .min_w_0()
        .h_full()
        .min_h_0()
        .bg(pal.bg_canvas)
        // 1. Header + KPI Strip
        .child(
            v_flex()
                .w_full()
                .px_5()
                .py_3()
                .gap_2p5()
                .bg(pal.bg_surface)
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    action_button(
                                        "fc-nav-back",
                                        tr(locale, "Back", "返回"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::ArrowLeft))
                                    .on_click(move |_, _, cx| {
                                        st_back.update(cx, |s, cx| {
                                            s.store.close_fact_cloud_explorer();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    Icon::new(LucideIcon::Globe)
                                        .size(pal.icon(16.0))
                                        .text_color(pal.accent),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(tr(
                                            locale,
                                            "OpenFact Local Fact Cloud (M15)",
                                            "OpenFact 本地事实云工作台 (M15)",
                                        )),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(pal.bg_code_inline)
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(stats_badge),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_wrap()
                                .child(render_kpi_pill(
                                    tr(locale, "Facts", "事实"),
                                    total_facts,
                                    pal.accent,
                                    pal.accent_soft,
                                    palette,
                                ))
                                .child(render_kpi_pill(
                                    tr(locale, "Verified", "已验证"),
                                    verified_cnt,
                                    pal.success,
                                    pal.success_soft,
                                    palette,
                                ))
                                .child(render_kpi_pill(
                                    tr(locale, "Negatives", "负向界定"),
                                    neg_cnt,
                                    pal.purple,
                                    pal.purple_soft,
                                    palette,
                                ))
                                .child(render_kpi_pill(
                                    tr(locale, "Staged", "待审"),
                                    staged_cnt,
                                    pal.warning,
                                    pal.warning_soft,
                                    palette,
                                ))
                                .child(render_kpi_pill(
                                    tr(locale, "Contested", "争议"),
                                    contested_cnt,
                                    pal.danger,
                                    pal.danger_soft,
                                    palette,
                                ))
                                .child(render_kpi_pill(
                                    tr(locale, "Edges", "边"),
                                    edges_cnt,
                                    pal.text_secondary,
                                    pal.bg_canvas,
                                    palette,
                                ))
                                .child(
                                    action_button(
                                        "fc-refresh-btn",
                                        tr(locale, "Refresh", "刷新"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::RotateCcw))
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, |s, cx| {
                                            s.store.refresh_fact_cloud_snapshot();
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Filter toolbar: Search + Target Version + Staged toggle + Reset
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(Input::new(search_input).cleanable(true)),
                        )
                        .child(
                            div()
                                .w(px(210.0))
                                .child(Input::new(version_input).cleanable(true)),
                        )
                        .child(
                            action_button(
                                "fc-toggle-staged",
                                if include_staged {
                                    tr(locale, "Staged: Shown", "待审: 显示")
                                } else {
                                    tr(locale, "Staged: Hidden", "待审: 隐藏")
                                },
                                if include_staged {
                                    ControlTone::Secondary
                                } else {
                                    ControlTone::Ghost
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_staged.update(cx, |s, cx| {
                                    s.store.fact_cloud.include_staged =
                                        !s.store.fact_cloud.include_staged;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "fc-reset-filters",
                                tr(locale, "Reset", "重置筛选"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                search_for_reset.update(cx, |i, cx| i.set_value("", window, cx));
                                version_for_reset.update(cx, |i, cx| i.set_value("", window, cx));
                                st_reset.update(cx, |s, cx| {
                                    s.store.fact_cloud.search_query.clear();
                                    s.store.fact_cloud.target_version.clear();
                                    s.store.fact_cloud.selected_vault = None;
                                    s.store.fact_cloud.tree_prefix.clear();
                                    s.store.fact_cloud.graph_relation_filter = None;
                                    s.store.fact_cloud.include_staged = true;
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Vault filter pills
                .when(!vaults.is_empty(), |col| {
                    let st_all_v = app_state.clone();
                    col.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                action_button(
                                    "fc-vault-all",
                                    tr(locale, "All Vaults", "全部 Vault"),
                                    if selected_vault.is_none() {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_all_v.update(cx, |s, cx| {
                                        s.store.fact_cloud.selected_vault = None;
                                        cx.notify();
                                    });
                                }),
                            )
                            .children(vaults.into_iter().map(|(v_name, cnt)| {
                                let is_sel = selected_vault.as_deref() == Some(v_name.as_str());
                                let st_v = app_state.clone();
                                let v_click = v_name.clone();
                                action_button(
                                    ElementId::Name(format!("fc-vault-{v_name}").into()),
                                    format!("{v_name} ({cnt})"),
                                    if is_sel {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let next = v_click.clone();
                                    st_v.update(cx, |s, cx| {
                                        s.store.fact_cloud.selected_vault = Some(next);
                                        cx.notify();
                                    });
                                })
                            })),
                    )
                })
                // 5-Tab Bar
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .pt_1()
                        .children(FactCloudTab::ALL.into_iter().map(|tab| {
                            let is_active = active_tab == tab;
                            let st_tab = app_state.clone();
                            let icon = match tab {
                                FactCloudTab::Board => LucideIcon::LayoutDashboard,
                                FactCloudTab::Tree => LucideIcon::FolderTree,
                                FactCloudTab::Graph => LucideIcon::GitBranch,
                                FactCloudTab::Curations => LucideIcon::Clock,
                                FactCloudTab::Scorecard => LucideIcon::Award,
                            };
                            action_button(
                                ElementId::Name(format!("fc-tab-{tab:?}").into()),
                                tab.label_for(locale),
                                if is_active {
                                    ControlTone::Primary
                                } else {
                                    ControlTone::Ghost
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(icon))
                            .on_click(move |_, _, cx| {
                                st_tab.update(cx, |s, cx| {
                                    s.store.fact_cloud.tab = tab;
                                    cx.notify();
                                });
                            })
                        })),
                ),
        )
        // Optional error banner
        .when_some(last_error, |col, err| {
            col.child(
                div()
                    .mx_5()
                    .mt_3()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(pal.danger_soft)
                    .border_1()
                    .border_color(pal.danger.opacity(0.35))
                    .text_size(pal.fonts.xs)
                    .text_color(pal.danger)
                    .child(err),
            )
        })
        // 2. Main Body + Pinned Right Detail Drawer
        .child(
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(if !store_initialized {
                    v_flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .p_8()
                        .child(
                            v_flex()
                                .max_w(px(520.0))
                                .p_6()
                                .gap_3()
                                .items_center()
                                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                                .child(
                                    Icon::new(LucideIcon::Globe)
                                        .size(pal.icon(28.0))
                                        .text_color(pal.accent),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(tr(
                                            locale,
                                            "Local Fact Cloud is not initialized yet",
                                            "本地事实云尚未初始化",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .text_color(pal.text_muted)
                                        .child(format!(
                                            "{}: {facts_dir_disp}",
                                            tr(locale, "Expected store path", "预期数据库目录")
                                        )),
                                )
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_secondary)
                                        .child("qioqio-harness fact add ...  |  qioqio-harness fact harvest --from-m14 ..."),
                                ),
                        )
                        .into_any_element()
                } else {
                    match active_tab {
                        FactCloudTab::Board => {
                            board_and_tree::render_facts_board(app_state, palette, cx)
                        }
                        FactCloudTab::Tree => {
                            board_and_tree::render_surface_tree(app_state, palette, cx)
                        }
                        FactCloudTab::Graph => {
                            graph_canvas::render_relation_graph_canvas(app_state, palette, cx)
                        }
                        FactCloudTab::Curations => {
                            curations_and_export::render_curations_and_aliases(
                                app_state, palette, cx,
                            )
                        }
                        FactCloudTab::Scorecard => {
                            curations_and_export::render_scorecard_and_export(
                                app_state, palette, cx,
                            )
                        }
                    }
                })
                .when(has_detail, |row| {
                    row.child(drawer::render_fact_detail_drawer(
                        app_state,
                        composer_input,
                        palette,
                        cx,
                    ))
                }),
        )
        .test_support()
        .into_any_element()
}
