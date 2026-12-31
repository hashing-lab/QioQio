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
use gpui_kit::{AppContext as _, Hsla};
use qioqio_facts::FactKind;

use super::*;
use crate::state::FactCloudTab;
use crate::ui::controls::{empty_state, style_flat_section};

fn open_or_toggle_new_fact_form(
    app_state: &Entity<AppState>,
    force_open: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (locale, need_title, need_claim, need_vault, need_surface) = {
        let store = &app_state.read(cx).store;
        let fc = &store.fact_cloud;
        (
            store.active_locale(),
            fc.new_fact_title_input.is_none(),
            fc.new_fact_claim_input.is_none(),
            fc.new_fact_vault_input.is_none(),
            fc.new_fact_surface_input.is_none(),
        )
    };
    let title_in = need_title.then(|| {
        cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(locale, "Fact title (required)", "事实标题（必填）"))
        })
    });
    let claim_in = need_claim.then(|| {
        cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "Claim or observation summary (required)",
                "核心声明或观察结论（必填）",
            ))
        })
    });
    let vault_in = need_vault.then(|| {
        cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(locale, "Vault (default: global)", "Vault（默认 global）"))
        })
    });
    let surface_in = need_surface.then(|| {
        cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "Surface path (optional, e.g. app/auth)",
                "路径（可选，如 app/auth）",
            ))
        })
    });
    app_state.update(cx, |s, cx| {
        if let Some(inp) = title_in {
            s.store.fact_cloud.new_fact_title_input = Some(inp);
        }
        if let Some(inp) = claim_in {
            s.store.fact_cloud.new_fact_claim_input = Some(inp);
        }
        if let Some(inp) = vault_in {
            s.store.fact_cloud.new_fact_vault_input = Some(inp);
        }
        if let Some(inp) = surface_in {
            s.store.fact_cloud.new_fact_surface_input = Some(inp);
        }
        s.store.fact_cloud.new_fact_open = if force_open {
            true
        } else {
            !s.store.fact_cloud.new_fact_open
        };
        cx.notify();
    });
}

fn render_kpi_pill(
    label: &str,
    value: usize,
    dot_color: Hsla,
    _bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .px_1p5()
        .py_0p5()
        .gap_1p5()
        .items_center()
        .child(
            div()
                .size(px(6.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(dot_color),
        )
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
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
    render_fact_cloud_surface(
        app_state,
        search_input,
        version_input,
        composer_input,
        false,
        palette,
        cx,
    )
}

/// Renders Fact Cloud inside the workspace Right Dock (`compact = !expanded_wide`).
pub fn render_fact_cloud_dock_view(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    version_input: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    expanded_wide: bool,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    render_fact_cloud_surface(
        app_state,
        search_input,
        version_input,
        composer_input,
        !expanded_wide,
        palette,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_fact_cloud_surface(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    version_input: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    compact: bool,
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

    let st_refresh = app_state.clone();
    let st_new_fact_btn = app_state.clone();
    let st_staged = app_state.clone();
    let st_reset = app_state.clone();
    let search_for_reset = search_input.clone();
    let version_for_reset = version_input.clone();
    let m15_enabled = store.is_fact_cloud_enabled_for_active_thread();
    let is_remote = fc.remote_host.is_some();
    let new_fact_open = fc.new_fact_open;
    let new_fact_kind = fc.new_fact_kind.clone();
    let new_fact_inputs = (
        fc.new_fact_title_input.clone(),
        fc.new_fact_claim_input.clone(),
        fc.new_fact_vault_input.clone(),
        fc.new_fact_surface_input.clone(),
    );

    let header_title_row = if compact {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(26.0))
                            .h(px(26.0))
                            .flex_shrink_0()
                            .rounded_md()
                            .bg(if m15_enabled {
                                pal.accent_soft
                            } else {
                                pal.bg_surface
                            })
                            .border_1()
                            .border_color(if m15_enabled {
                                pal.accent.opacity(0.28)
                            } else {
                                pal.border_subtle
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(LucideIcon::Globe)
                                    .size(pal.icon(13.5))
                                    .text_color(if m15_enabled {
                                        pal.accent
                                    } else {
                                        pal.text_muted
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(pal.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(pal.text_primary)
                                            .truncate()
                                            .child(
                                                if let Some(ref host) =
                                                    store.fact_cloud.remote_host
                                                {
                                                    match locale {
                                                        Locale::EnUs => {
                                                            format!("Remote Fact Cloud · {host}")
                                                        }
                                                        Locale::ZhCn => {
                                                            format!("远端事实云 · {host}")
                                                        }
                                                    }
                                                } else {
                                                    tr(locale, "Fact Cloud", "本地事实云")
                                                        .to_owned()
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded_sm()
                                            .bg(pal.bg_surface)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .font_family(pal.mono_font_family)
                                            .text_size(pal.fonts.micro)
                                            .text_color(pal.text_muted)
                                            .child(stats_badge),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(if m15_enabled {
                                        pal.success
                                    } else {
                                        pal.text_muted
                                    })
                                    .truncate()
                                    .child(if m15_enabled {
                                        tr(locale, "M15 Active", "M15 已启用")
                                    } else {
                                        tr(locale, "M15 Global Store", "M15 全局事实库")
                                    }),
                            ),
                    ),
            )
            .child(
                icon_button(
                    "fc-refresh-btn",
                    LucideIcon::RotateCcw,
                    ControlSize::Compact,
                    palette,
                )
                .tooltip(tr(locale, "Refresh Fact Cloud", "刷新本地事实云"))
                .on_click(move |_, _, cx| {
                    st_refresh.update(cx, |s, cx| {
                        s.refresh_fact_cloud_live(cx);
                    });
                }),
            )
            .into_any_element()
    } else {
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
                        Icon::new(LucideIcon::Globe)
                            .size(pal.icon(16.0))
                            .text_color(pal.accent),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(pal.text_primary)
                            .child(if let Some(ref host) = store.fact_cloud.remote_host {
                                match locale {
                                    Locale::EnUs => {
                                        format!("OpenFact Remote Fact Cloud · {host} (M15)")
                                    }
                                    Locale::ZhCn => {
                                        format!("OpenFact 远端事实云工作台 · {host} (M15)")
                                    }
                                }
                            } else {
                                tr(
                                    locale,
                                    "OpenFact Local Fact Cloud (M15)",
                                    "OpenFact 本地事实云工作台 (M15)",
                                )
                                .to_owned()
                            }),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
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
                        pal.text_secondary,
                        pal.bg_canvas,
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
                            "fc-new-fact-btn",
                            tr(locale, "New fact", "新建事实"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Plus))
                        .selected(new_fact_open)
                        .disabled(is_remote)
                        .on_click(move |_, window, cx| {
                            open_or_toggle_new_fact_form(&st_new_fact_btn, false, window, cx);
                        }),
                    )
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
                                s.refresh_fact_cloud_live(cx);
                            });
                        }),
                    ),
            )
            .into_any_element()
    };

    v_flex()
        .id("fact-cloud-explorer-root")
        .flex_1()
        .w_full()
        .min_w_0()
        .h_full()
        .min_h_0()
        .bg(if compact {
            pal.bg_sidebar
        } else {
            pal.bg_canvas
        })
        // 1. Header + KPI Strip
        .child(
            v_flex()
                .w_full()
                .when(compact, |el| el.px_3p5().py_2p5().gap_2().bg(pal.bg_sidebar))
                .when(!compact, |el| el.px_5().py_3().gap_2p5().bg(pal.bg_surface))
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(header_title_row)
                .when(compact && store_initialized, |hdr| {
                    hdr.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_1()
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
                            .when(neg_cnt > 0, |row| {
                                row.child(render_kpi_pill(
                                    tr(locale, "Neg", "负向"),
                                    neg_cnt,
                                    pal.text_secondary,
                                    pal.bg_canvas,
                                    palette,
                                ))
                            })
                            .when(staged_cnt > 0, |row| {
                                row.child(render_kpi_pill(
                                    tr(locale, "Staged", "待审"),
                                    staged_cnt,
                                    pal.warning,
                                    pal.warning_soft,
                                    palette,
                                ))
                            })
                            .when(contested_cnt > 0, |row| {
                                row.child(render_kpi_pill(
                                    tr(locale, "Contested", "争议"),
                                    contested_cnt,
                                    pal.danger,
                                    pal.danger_soft,
                                    palette,
                                ))
                            })
                            .child(render_kpi_pill(
                                tr(locale, "Edges", "边"),
                                edges_cnt,
                                pal.text_secondary,
                                pal.bg_surface,
                                palette,
                            )),
                    )
                })
                // Filter toolbar: Search + Target Version + Staged toggle + Reset
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(if compact { 180.0 } else { 220.0 }))
                                .child(Input::new(search_input).cleanable(true)),
                        )
                        .child(
                            div()
                                .when(compact, |el| el.flex_1().min_w(px(120.0)))
                                .when(!compact, |el| el.w(px(210.0)))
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
                                    tr(locale, "All vaults", "全部 Vault"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .selected(selected_vault.is_none())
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
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .selected(is_sel)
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
                        .gap_1()
                        .flex_wrap()
                        .pt_0p5()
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
                            let label = if compact {
                                tab.short_label_for(locale)
                            } else {
                                tab.label_for(locale)
                            };
                            action_button(
                                ElementId::Name(format!("fc-tab-{tab:?}").into()),
                                label,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(is_active)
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
        // Optional inline "New fact" form (flat hairline section, wired directly to FactStore)
        .when(new_fact_open && !is_remote, |col| {
            if let (Some(title_in), Some(claim_in), Some(vault_in), Some(surface_in)) =
                new_fact_inputs.clone()
            {
                let can_save = !title_in.read(cx).value().trim().is_empty()
                    && !claim_in.read(cx).value().trim().is_empty();
                let st_cancel = app_state.clone();
                let st_save = app_state.clone();
                let t_save = title_in.clone();
                let c_save = claim_in.clone();
                let v_save = vault_in.clone();
                let s_save = surface_in.clone();
                let kind_save = new_fact_kind.clone();
                let kinds: [(FactKind, &str, &str); 5] = [
                    (FactKind::Observation, "Observation", "观察"),
                    (FactKind::Mechanism, "Mechanism", "机制"),
                    (FactKind::Invariant, "Invariant", "不变量"),
                    (FactKind::Hypothesis, "Hypothesis", "假设"),
                    (FactKind::Constraint, "Constraint", "约束"),
                ];
                col.child(
                    style_flat_section(
                        v_flex()
                            .id("fc-new-fact-form")
                            .w_full()
                            .when(compact, |el| el.px_3p5().py_2p5().gap_2())
                            .when(!compact, |el| el.px_5().py_3().gap_2())
                            .bg(pal.bg_surface)
                            .border_b_1()
                            .border_color(pal.border_subtle),
                        &pal,
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(pal.text_primary)
                                    .child(tr(locale, "New fact", "新建事实")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_wrap()
                                    .children(kinds.into_iter().map(|(k, en, zh)| {
                                        let active = new_fact_kind == k;
                                        let st_k = app_state.clone();
                                        let k_set = k.clone();
                                        action_button(
                                            ElementId::Name(
                                                format!("fc-new-kind-{}", k.as_str()).into(),
                                            ),
                                            tr(locale, en, zh),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .selected(active)
                                        .on_click(move |_, _, cx| {
                                            let next = k_set.clone();
                                            st_k.update(cx, |s, cx| {
                                                s.store.fact_cloud.new_fact_kind = next;
                                                cx.notify();
                                            });
                                        })
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(180.0))
                                    .child(Input::new(&title_in).small()),
                            )
                            .child(
                                div()
                                    .w(px(if compact { 140.0 } else { 170.0 }))
                                    .child(Input::new(&vault_in).small()),
                            )
                            .child(
                                div()
                                    .w(px(if compact { 160.0 } else { 210.0 }))
                                    .child(Input::new(&surface_in).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&claim_in).small()),
                            )
                            .child(
                                action_button(
                                    "fc-new-fact-cancel",
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.fact_cloud.new_fact_open = false;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "fc-new-fact-save",
                                    tr(locale, "Save fact", "保存事实"),
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!can_save)
                                .on_click(move |_, window, cx| {
                                    let title = t_save.read(cx).value().to_string();
                                    let claim = c_save.read(cx).value().to_string();
                                    let vault = v_save.read(cx).value().to_string();
                                    let surface = s_save.read(cx).value().to_string();
                                    let kind = kind_save.clone();
                                    let saved = st_save.update(cx, |s, cx| {
                                        let ok = s
                                            .store
                                            .add_local_fact(title, claim, vault, surface, kind)
                                            .is_ok();
                                        cx.notify();
                                        ok
                                    });
                                    if saved {
                                        t_save.update(cx, |i, cx| i.set_value("", window, cx));
                                        c_save.update(cx, |i, cx| i.set_value("", window, cx));
                                        s_save.update(cx, |i, cx| i.set_value("", window, cx));
                                    }
                                }),
                            ),
                    ),
                )
            } else {
                col
            }
        })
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
        // 2. Main Body + Pinned Right Detail Drawer (full-width inline view in compact dock)
        .child(if compact && has_detail {
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(drawer::render_fact_detail_drawer(
                    app_state,
                    composer_input,
                    true,
                    palette,
                    cx,
                ))
        } else {
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(if !store_initialized {
                    let st_empty_new = app_state.clone();
                    v_flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .when(compact, gpui_kit::Styled::p_4)
                        .when(!compact, gpui_kit::Styled::p_8)
                        .child(empty_state(tr(
                            locale,
                            "Local Fact Cloud is not initialized yet",
                            "本地事实云尚未初始化",
                        )))
                        .when(!facts_dir_disp.is_empty(), |col| {
                            col.child(
                                div()
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(format!(
                                        "{}: {facts_dir_disp}",
                                        tr(locale, "Store path", "数据库目录")
                                    )),
                            )
                        })
                        .when(!is_remote, |col| {
                            col.child(
                                action_button(
                                    "fc-empty-new-fact",
                                    tr(locale, "Create first fact", "新建第一条事实"),
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Plus))
                                .on_click(move |_, window, cx| {
                                    open_or_toggle_new_fact_form(&st_empty_new, true, window, cx);
                                }),
                            )
                        })
                        .into_any_element()
                } else {
                    match active_tab {
                        FactCloudTab::Board => {
                            board_and_tree::render_facts_board(app_state, compact, palette, cx)
                        }
                        FactCloudTab::Tree => {
                            board_and_tree::render_surface_tree(app_state, compact, palette, cx)
                        }
                        FactCloudTab::Graph => graph_canvas::render_relation_graph_canvas(
                            app_state, compact, palette, cx,
                        ),
                        FactCloudTab::Curations => {
                            curations_and_export::render_curations_and_aliases(
                                app_state, compact, palette, cx,
                            )
                        }
                        FactCloudTab::Scorecard => {
                            curations_and_export::render_scorecard_and_export(
                                app_state, compact, palette, cx,
                            )
                        }
                    }
                })
                .when(has_detail, |row| {
                    row.child(drawer::render_fact_detail_drawer(
                        app_state,
                        composer_input,
                        false,
                        palette,
                        cx,
                    ))
                })
        })
        .test_support()
        .into_any_element()
}
