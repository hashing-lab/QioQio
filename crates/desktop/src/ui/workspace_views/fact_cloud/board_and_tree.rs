//! Tab 1 (`Facts Board` — 4 columns) and Tab 2 (`Surface Tree` — hierarchical prefix filter)
//! for the pure-Rust GPUI Fact Cloud Explorer.

use std::collections::BTreeMap;

use gpui_kit::Hsla;
use qioqio_facts::{DisputeState, FactKind, FactRecord, LifecycleState, VerificationStatus};

use super::super::*;
use crate::state::fact_version_drift_warning;

pub(super) fn render_fact_card(
    app_state: &Entity<AppState>,
    fact: &FactRecord,
    target_version: &str,
    selected: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let fact_id = fact.id.clone();
    let st_sel = app_state.clone();
    let drift = fact_version_drift_warning(fact, target_version);
    let is_staged = fact.lifecycle == LifecycleState::Staged;
    let is_contested = fact.dispute_state == DisputeState::Contested;
    let status_fg = match fact.verification_status {
        VerificationStatus::IndependentlyReproduced => pal.success,
        VerificationStatus::Verified => pal.accent,
        VerificationStatus::Refuted => pal.danger,
        VerificationStatus::Superseded => pal.text_muted,
        VerificationStatus::Observed | VerificationStatus::Hypothesis => pal.warning,
    };

    let claim_preview: String = fact.claim.chars().take(160).collect();
    let claim_disp = if fact.claim.chars().count() > 160 {
        format!("{claim_preview}…")
    } else {
        claim_preview
    };

    v_flex()
        .id(ElementId::Name(format!("fc-card-{}", fact.id).into()))
        .w_full()
        .p_3()
        .gap_1p5()
        .cursor_pointer()
        .rounded_lg()
        .bg(if selected {
            pal.accent_soft
        } else {
            pal.bg_surface
        })
        .border_1()
        .border_color(if selected {
            pal.accent
        } else {
            pal.border_subtle
        })
        .hover(|s| s.border_color(pal.accent.opacity(0.75)))
        .on_click(move |_, _, cx| {
            let id = fact_id.clone();
            st_sel.update(cx, |s, cx| {
                s.store.select_fact_cloud_fact(Some(id));
                cx.notify();
            });
        })
        .child(
            div()
                .text_size(pal.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(pal.text_primary)
                .line_height(gpui_kit::relative(1.35))
                .child(fact.title.clone()),
        )
        .child(
            div()
                .text_size(pal.fonts.micro)
                .text_color(pal.text_secondary)
                .line_height(gpui_kit::relative(1.4))
                .child(claim_disp),
        )
        .when_some(fact.untested_gap.clone(), |col, gap| {
            col.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(pal.warning_soft)
                    .border_1()
                    .border_color(pal.warning.opacity(0.32))
                    .text_size(pal.fonts.micro)
                    .text_color(pal.warning)
                    .child(format!("untested_gap: {gap}")),
            )
        })
        .when_some(drift, |col, warn| {
            col.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(pal.danger_soft)
                    .border_1()
                    .border_color(pal.danger.opacity(0.35))
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.micro)
                    .text_color(pal.danger)
                    .child(warn),
            )
        })
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .flex_wrap()
                .pt_0p5()
                .child(badge_pill(&fact.vault, pal.text_secondary, pal.bg_canvas, &pal))
                .child(badge_pill(
                    fact.kind.as_str(),
                    pal.accent,
                    pal.accent_soft,
                    &pal,
                ))
                .child(badge_pill(
                    fact.verification_status.as_str(),
                    status_fg,
                    pal.bg_canvas,
                    &pal,
                ))
                .when(is_staged, |row| {
                    row.child(badge_pill(
                        tr(locale, "staged", "待审"),
                        pal.warning,
                        pal.warning_soft,
                        &pal,
                    ))
                })
                .when(is_contested, |row| {
                    row.child(badge_pill("CONTESTED", pal.danger, pal.danger_soft, &pal))
                }),
        )
        .when(!fact.surface.trim().is_empty(), |col| {
            col.child(
                div()
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .truncate()
                    .child(fact.surface.clone()),
            )
        })
        .test_support()
        .into_any_element()
}

fn badge_pill(text: &str, fg: Hsla, bg: Hsla, pal: &DesktopPalette) -> AnyElement {
    div()
        .px_1p5()
        .py(px(1.0))
        .rounded_sm()
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.28))
        .font_family(pal.mono_font_family)
        .text_size(pal.fonts.micro)
        .text_color(fg)
        .child(text.to_owned())
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_board_column(
    app_state: &Entity<AppState>,
    id: &'static str,
    title: &str,
    accent: Hsla,
    facts: &[&FactRecord],
    target_version: &str,
    selected_id: Option<&str>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    v_flex()
        .id(id)
        .flex_1()
        .min_w(px(250.0))
        .p_2p5()
        .gap_2()
        .rounded_xl()
        .bg(pal.bg_sidebar)
        .border_1()
        .border_color(pal.border_subtle)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pb_1p5()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_sm()
                        .bg(pal.bg_surface)
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(format!("{}", facts.len())),
                ),
        )
        .when(facts.is_empty(), |col| {
            col.child(
                div()
                    .py_6()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(tr(locale, "No matching facts", "暂无匹配事实")),
            )
        })
        .children(facts.iter().map(|f| {
            render_fact_card(
                app_state,
                f,
                target_version,
                selected_id == Some(f.id.as_str()),
                locale,
                palette,
            )
        }))
        .test_support()
        .into_any_element()
}

pub(super) fn render_facts_board(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let fc = &store.fact_cloud;
    let filtered = fc.filtered_facts();
    let tv = fc.target_version.clone();
    let sel = fc.selected_fact_id.clone();

    let mut verified = Vec::new();
    let mut staged = Vec::new();
    let mut negatives = Vec::new();
    let mut contested = Vec::new();

    for f in filtered {
        if f.dispute_state == DisputeState::Contested
            || matches!(
                f.verification_status,
                VerificationStatus::Refuted | VerificationStatus::Superseded
            )
            || f.lifecycle == LifecycleState::Archived
        {
            contested.push(f);
        } else if matches!(f.kind, FactKind::NegativeFinding) {
            negatives.push(f);
        } else if f.lifecycle == LifecycleState::Staged
            || matches!(
                f.verification_status,
                VerificationStatus::Hypothesis | VerificationStatus::Observed
            )
        {
            staged.push(f);
        } else {
            verified.push(f);
        }
    }

    div()
        .id("fc-board-scroll")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .p_4()
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap_3()
                .flex_wrap()
                .child(render_board_column(
                    app_state,
                    "fc-col-verified",
                    tr(locale, "Verified & Active", "已验证有效"),
                    palette.success,
                    &verified,
                    &tv,
                    sel.as_deref(),
                    locale,
                    palette,
                ))
                .child(render_board_column(
                    app_state,
                    "fc-col-staged",
                    tr(locale, "Observed / Staged", "观测与待审候选"),
                    palette.warning,
                    &staged,
                    &tv,
                    sel.as_deref(),
                    locale,
                    palette,
                ))
                .child(render_board_column(
                    app_state,
                    "fc-col-negatives",
                    tr(locale, "Bounded Negatives", "有界负向界定"),
                    palette.purple,
                    &negatives,
                    &tv,
                    sel.as_deref(),
                    locale,
                    palette,
                ))
                .child(render_board_column(
                    app_state,
                    "fc-col-contested",
                    tr(locale, "Contested / Historical", "争议与历史"),
                    palette.danger,
                    &contested,
                    &tv,
                    sel.as_deref(),
                    locale,
                    palette,
                )),
        )
        .into_any_element()
}

pub(super) fn render_surface_tree(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let fc = &store.fact_cloud;
    let filtered = fc.filtered_facts();
    let selected_prefix = fc.tree_prefix.clone();
    let tv = fc.target_version.clone();
    let sel_id = fc.selected_fact_id.clone();

    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in &filtered {
        let surf = if f.surface.trim().is_empty() {
            "(unaddressed)"
        } else {
            f.surface.trim()
        };
        let segs: Vec<&str> = surf
            .split(['/', ':'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if segs.is_empty() {
            *prefix_counts.entry("(unaddressed)".to_owned()).or_insert(0) += 1;
        } else {
            let mut acc = String::new();
            for s in segs {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(s);
                *prefix_counts.entry(acc.clone()).or_insert(0) += 1;
            }
        }
    }

    let matching: Vec<&FactRecord> = filtered
        .iter()
        .copied()
        .filter(|f| {
            if selected_prefix.is_empty() {
                return true;
            }
            let normalized = f.surface.replace("::", "/").replace(':', "/");
            normalized.starts_with(&selected_prefix)
                || (selected_prefix == "(unaddressed)" && f.surface.trim().is_empty())
        })
        .collect();

    let st_all = app_state.clone();

    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .p_4()
        .gap_3()
        // Left prefix tree
        .child(
            div()
                .id("fc-tree-left-scroll")
                .w(px(300.0))
                .flex_shrink_0()
                .h_full()
                .overflow_y_scrollbar()
                .p_2p5()
                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(locale, "Structural Surface Tree", "结构化路径树")),
                        )
                        .child(
                            h_flex()
                                .id("fc-tree-all")
                                .w_full()
                                .px_2()
                                .py_1p5()
                                .rounded_md()
                                .cursor_pointer()
                                .justify_between()
                                .bg(if selected_prefix.is_empty() {
                                    pal.accent_soft
                                } else {
                                    pal.bg_surface
                                })
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_all.update(cx, |s, cx| {
                                        s.store.fact_cloud.tree_prefix.clear();
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_primary)
                                        .child(tr(locale, "All Surfaces", "全部路径")),
                                )
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!("{}", filtered.len())),
                                )
                                .test_support(),
                        )
                        .children(prefix_counts.into_iter().map(|(prefix, count)| {
                            let depth = prefix.matches('/').count();
                            let active = selected_prefix == prefix;
                            let st_p = app_state.clone();
                            let p_click = prefix.clone();
                            h_flex()
                                .id(ElementId::Name(format!("fc-tree-{prefix}").into()))
                                .w_full()
                                .pl(px(8.0 + (depth as f32 * 12.0).min(48.0)))
                                .pr_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .justify_between()
                                .gap_2()
                                .bg(if active {
                                    pal.accent_soft
                                } else {
                                    pal.bg_surface
                                })
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    let p = p_click.clone();
                                    st_p.update(cx, |s, cx| {
                                        s.store.fact_cloud.tree_prefix = p;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(if active {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        })
                                        .truncate()
                                        .child(prefix),
                                )
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!("{count}")),
                                )
                        })),
                ),
        )
        // Right filtered fact list
        .child(
            div()
                .id("fc-tree-right-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .children(matching.into_iter().map(|f| {
                            render_fact_card(
                                app_state,
                                f,
                                &tv,
                                sel_id.as_deref() == Some(f.id.as_str()),
                                locale,
                                palette,
                            )
                        })),
                ),
        )
        .into_any_element()
}
