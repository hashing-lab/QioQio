//! Tab 4 (`Curations & Aliases`) and Tab 5 (`Scorecard & Export Redaction Preview`)
//! for the pure-Rust GPUI Fact Cloud Explorer.

use super::super::*;

pub(super) fn render_curations_and_aliases(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let Some(snap) = store.fact_cloud.snapshot.as_ref() else {
        return div().into_any_element();
    };

    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .p_4()
        .gap_3()
        // Left: Entity Aliases
        .child(
            div()
                .id("fc-aliases-scroll")
                .w(px(340.0))
                .flex_shrink_0()
                .h_full()
                .overflow_y_scrollbar()
                .p_3()
                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(format!(
                                    "{} ({})",
                                    tr(locale, "Entity Aliases", "实体前缀别名"),
                                    snap.aliases.len()
                                )),
                        )
                        .when(snap.aliases.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_4()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(locale, "No aliases recorded.", "暂无前缀别名映射。")),
                            )
                        })
                        .children(snap.aliases.iter().map(|a| {
                            v_flex()
                                .w_full()
                                .p_2()
                                .gap_0p5()
                                .rounded_md()
                                .bg(pal.bg_canvas)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_primary)
                                        .child(format!(
                                            "{} -> {}",
                                            a.supersedes_prefix, a.active_prefix
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!("{} · {}", a.vault, a.reason)),
                                )
                        })),
                ),
        )
        // Right: Append-Only Curation Log
        .child(
            div()
                .id("fc-curations-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scrollbar()
                .p_3()
                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(format!(
                                    "{} ({})",
                                    tr(locale, "Append-Only Curation Log", "不可变审计日志"),
                                    snap.curations.len()
                                )),
                        )
                        .children(snap.curations.iter().map(|c| {
                            let st_open = app_state.clone();
                            let fid_opt = c.fact_id.clone();
                            let ts: String = c.recorded_at.chars().take(19).collect();
                            h_flex()
                                .id(ElementId::Name(format!("fc-cur-{}", c.id).into()))
                                .w_full()
                                .p_2()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .bg(pal.bg_canvas)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .when_some(fid_opt, |row, fid| {
                                    row.cursor_pointer()
                                        .hover(|s| s.border_color(pal.accent.opacity(0.6)))
                                        .on_click(move |_, _, cx| {
                                            let id = fid.clone();
                                            st_open.update(cx, |s, cx| {
                                                s.store.select_fact_cloud_fact(Some(id));
                                                cx.notify();
                                            });
                                        })
                                })
                                .child(
                                    div()
                                        .w(px(138.0))
                                        .flex_shrink_0()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(ts),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(pal.accent_soft)
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.accent)
                                        .child(c.kind.as_str().to_owned()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_primary)
                                        .truncate()
                                        .child(format!("{} · {}", c.actor, c.reason)),
                                )
                        })),
                ),
        )
        .into_any_element()
}

pub(super) fn render_scorecard_and_export(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let fc = &store.fact_cloud;
    let Some(snap) = fc.snapshot.as_ref() else {
        return div().into_any_element();
    };

    let inc_int = fc.include_internal_export;
    let inc_priv = fc.include_private_export;
    let dry_rep = fc.dry_run_report.clone();
    let last_exp_path = fc.last_export_path.clone();

    let st_tog_int = app_state.clone();
    let st_tog_priv = app_state.clone();
    let st_dry_run = app_state.clone();
    let st_export = app_state.clone();

    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .p_4()
        .gap_3()
        // Left: Contributor Scorecard
        .child(
            div()
                .id("fc-scorecard-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scrollbar()
                .p_3()
                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(
                                    locale,
                                    "Outcome-Grounded Contributor Scorecard",
                                    "基于复用结果的贡献者记分卡",
                                )),
                        )
                        .when(snap.scorecard.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_4()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "No contributor metrics yet.",
                                        "暂无贡献者统计数据。",
                                    )),
                            )
                        })
                        .children(snap.scorecard.iter().map(|s| {
                            h_flex()
                                .w_full()
                                .p_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded_md()
                                .bg(pal.bg_canvas)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_primary)
                                        .truncate()
                                        .child(s.origin_key.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_secondary)
                                        .child(format!(
                                            "new:{}  ver:{}/{}  yield:{}/{}  rej:{}",
                                            s.facts_created,
                                            s.verified_count,
                                            s.reproduced_count,
                                            s.downstream_yield,
                                            s.breakthroughs,
                                            s.contradicted_rejects
                                        )),
                                )
                        })),
                ),
        )
        // Right: Export & M10 Redaction Dry-Run Preview
        .child(
            div()
                .id("fc-export-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scrollbar()
                .p_3()
                .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .pb_1p5()
                                .border_b_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(
                                    locale,
                                    "OpenFact Pack Export & Redaction Preview",
                                    "OpenFact Pack 脱敏导出预览",
                                )),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(
                                    locale,
                                    "Exports only Shareable facts by default and runs M10 + PackRedactor secret/local-path scrubbing.",
                                    "默认仅导出 Shareable 事实，并强制经过 M10 与本机路径脱敏清洗。",
                                )),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .flex_wrap()
                                .child(
                                    action_button(
                                        "fc-exp-tog-int",
                                        if inc_int {
                                            tr(locale, "Internal: ON", "含 Internal: 开")
                                        } else {
                                            tr(locale, "Internal: OFF", "含 Internal: 关")
                                        },
                                        if inc_int {
                                            ControlTone::Secondary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_tog_int.update(cx, |s, cx| {
                                            s.store.fact_cloud.include_internal_export =
                                                !s.store.fact_cloud.include_internal_export;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "fc-exp-tog-priv",
                                        if inc_priv {
                                            tr(locale, "Private: ON", "含 Private: 开")
                                        } else {
                                            tr(locale, "Private: OFF", "含 Private: 关")
                                        },
                                        if inc_priv {
                                            ControlTone::Secondary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_tog_priv.update(cx, |s, cx| {
                                            s.store.fact_cloud.include_private_export =
                                                !s.store.fact_cloud.include_private_export;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "fc-exp-dry-run",
                                        tr(locale, "Run Dry-Run Preview", "执行脱敏 Dry-Run 预览"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_dry_run.update(cx, |s, cx| {
                                            s.store.run_fact_cloud_export(true);
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "fc-exp-archive",
                                        tr(locale, "Export .ofpack.tar.gz", "导出 .ofpack.tar.gz"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_export.update(cx, |s, cx| {
                                            s.store.run_fact_cloud_export(false);
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                        .when_some(last_exp_path, |col, path| {
                            col.child(
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(pal.success_soft)
                                    .border_1()
                                    .border_color(pal.success.opacity(0.32))
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.success)
                                    .child(format!(
                                        "{}: {path}",
                                        tr(locale, "Saved archive", "已导出归档")
                                    )),
                            )
                        })
                        .when_some(dry_rep, |col, rep| {
                            let summary_json = serde_json::to_string_pretty(&rep.manifest)
                                .unwrap_or_else(|_| "{}".to_owned());
                            col.child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .child(stat_box(
                                        tr(locale, "Exportable Facts", "可导出事实"),
                                        rep.manifest.record_counts.facts,
                                        pal.success,
                                        &pal,
                                    ))
                                    .child(stat_box(
                                        tr(locale, "Secrets Redacted", "脱敏密钥"),
                                        rep.manifest.redaction_report.secrets_redacted,
                                        pal.warning,
                                        &pal,
                                    ))
                                    .child(stat_box(
                                        tr(locale, "Paths Redacted", "脱敏路径"),
                                        rep.manifest.redaction_report.local_paths_redacted,
                                        pal.accent,
                                        &pal,
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .p_2p5()
                                    .rounded_lg()
                                    .bg(pal.bg_canvas)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .line_height(gpui_kit::relative(1.45))
                                    .text_color(pal.text_secondary)
                                    .child(summary_json),
                            )
                        }),
                ),
        )
        .into_any_element()
}

fn stat_box(label: &str, value: usize, fg: gpui_kit::Hsla, pal: &DesktopPalette) -> AnyElement {
    v_flex()
        .flex_1()
        .p_2()
        .gap_0p5()
        .rounded_md()
        .bg(pal.bg_canvas)
        .border_1()
        .border_color(fg.opacity(0.32))
        .child(
            div()
                .text_size(pal.fonts.micro)
                .text_color(pal.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(pal.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(format!("{value}")),
        )
        .into_any_element()
}
