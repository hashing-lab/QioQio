//! Tab 4 (`Curations & Aliases`) and Tab 5 (`Scorecard & Export Redaction Preview`)
//! for the pure-Rust GPUI Fact Cloud Explorer.

use super::super::*;
use crate::ui::controls::empty_state;

pub(super) fn render_curations_and_aliases(
    app_state: &Entity<AppState>,
    compact: bool,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let Some(snap) = store.fact_cloud.snapshot.as_ref() else {
        return div().into_any_element();
    };

    let aliases_body = v_flex()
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
                    tr(locale, "Entity aliases", "实体前缀别名"),
                    snap.aliases.len()
                )),
        )
        .when(snap.aliases.is_empty(), |col| {
            col.child(empty_state(tr(
                locale,
                "No aliases recorded.",
                "暂无前缀别名映射。",
            )))
        })
        .children(snap.aliases.iter().map(|a| {
            v_flex()
                .w_full()
                .py_2()
                .px_1p5()
                .gap_0p5()
                .border_b_1()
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
        }));

    let curations_body = v_flex()
        .w_full()
        .gap_0p5()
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
                    tr(locale, "Append-only curation log", "不可变审计日志"),
                    snap.curations.len()
                )),
        )
        .when(snap.curations.is_empty(), |col| {
            col.child(empty_state(tr(
                locale,
                "No curation events yet.",
                "暂无审计记录。",
            )))
        })
        .children(snap.curations.iter().map(|c| {
            let st_open = app_state.clone();
            let fid_opt = c.fact_id.clone();
            let ts: String = c.recorded_at.chars().take(19).collect();
            let row_shell = h_flex()
                .id(ElementId::Name(format!("fc-cur-{}", c.id).into()))
                .w_full()
                .py_2()
                .px_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(pal.border_subtle)
                .when_some(fid_opt, |row, fid| {
                    row.cursor_pointer()
                        .rounded_sm()
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            let id = fid.clone();
                            st_open.update(cx, |s, cx| {
                                s.select_fact_cloud_fact_live(Some(id), cx);
                                cx.notify();
                            });
                        })
                });
            if compact {
                row_shell
                    .child(
                        div()
                            .flex_shrink_0()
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
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_primary)
                                    .truncate()
                                    .child(format!("{} · {}", c.actor, c.reason)),
                            )
                            .child(
                                div()
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(ts),
                            ),
                    )
            } else {
                row_shell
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
            }
        }));

    if compact {
        return div()
            .id("fc-curations-compact-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scrollbar()
            .p_3()
            .child(
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .child(
                        div()
                            .w_full()
                            .p_2p5()
                            .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                            .child(curations_body),
                    )
                    .child(
                        div()
                            .w_full()
                            .p_2p5()
                            .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                            .child(aliases_body),
                    ),
            )
            .into_any_element();
    }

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
                .child(aliases_body),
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
                .child(curations_body),
        )
        .into_any_element()
}

pub(super) fn render_scorecard_and_export(
    app_state: &Entity<AppState>,
    compact: bool,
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
    let is_remote = fc.remote_host.is_some();
    let dry_rep = fc.dry_run_report.clone();
    let last_exp_path = fc.last_export_path.clone();

    let st_tog_int = app_state.clone();
    let st_tog_priv = app_state.clone();
    let st_dry_run = app_state.clone();
    let st_export = app_state.clone();

    let scorecard_body = v_flex()
        .w_full()
        .gap_0p5()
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
                    "Contributor scorecard",
                    "基于复用结果的贡献者记分卡",
                )),
        )
        .when(snap.scorecard.is_empty(), |col| {
            col.child(empty_state(tr(
                locale,
                "No contributor metrics yet.",
                "暂无贡献者统计数据。",
            )))
        })
        .children(snap.scorecard.iter().map(|s| {
            let stats_txt = format!(
                "new:{}  ver:{}/{}  yield:{}/{}  rej:{}",
                s.facts_created,
                s.verified_count,
                s.reproduced_count,
                s.downstream_yield,
                s.breakthroughs,
                s.contradicted_rejects
            );
            if compact {
                v_flex()
                    .w_full()
                    .py_2()
                    .px_1p5()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(pal.border_subtle)
                    .child(
                        div()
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
                            .child(stats_txt),
                    )
                    .into_any_element()
            } else {
                h_flex()
                    .w_full()
                    .py_2()
                    .px_1p5()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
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
                            .child(stats_txt),
                    )
                    .into_any_element()
            }
        }));

    let export_body = v_flex()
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
                    "OpenFact pack export & redaction preview",
                    "OpenFact Pack 脱敏导出预览",
                )),
        )
        .child(
            div()
                .text_size(pal.fonts.micro)
                .text_color(pal.text_muted)
                .child(if is_remote {
                    tr(
                        locale,
                        "Pack export reads local facts.db and is disabled while connected to a remote SSH session.",
                        "Pack 导出仅作用于本机 facts.db，连接远端 SSH 会话时已禁用，避免误导出本机数据。",
                    )
                } else {
                    tr(
                        locale,
                        "Exports only Shareable facts by default and runs M10 + PackRedactor secret/local-path scrubbing.",
                        "默认仅导出 Shareable 事实，并强制经过 M10 与本机路径脱敏清洗。",
                    )
                }),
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
                            tr(locale, "Internal: On", "含 Internal: 开")
                        } else {
                            tr(locale, "Internal: Off", "含 Internal: 关")
                        },
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .selected(inc_int)
                    .disabled(is_remote)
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
                            tr(locale, "Private: On", "含 Private: 开")
                        } else {
                            tr(locale, "Private: Off", "含 Private: 关")
                        },
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .selected(inc_priv)
                    .disabled(is_remote)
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
                        tr(locale, "Run dry-run preview", "执行脱敏 Dry-Run 预览"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .disabled(is_remote)
                    .when(is_remote, |btn| {
                        btn.tooltip(tr(
                            locale,
                            "Unavailable for remote SSH sessions",
                            "远端 SSH 会话暂不支持导出",
                        ))
                    })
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
                    .disabled(is_remote)
                    .when(is_remote, |btn| {
                        btn.tooltip(tr(
                            locale,
                            "Unavailable for remote SSH sessions",
                            "远端 SSH 会话暂不支持导出",
                        ))
                    })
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
            let summary_json =
                serde_json::to_string_pretty(&rep.manifest).unwrap_or_else(|_| "{}".to_owned());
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
        });

    if compact {
        return div()
            .id("fc-scorecard-compact-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scrollbar()
            .p_3()
            .child(
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .child(
                        div()
                            .w_full()
                            .p_2p5()
                            .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                            .child(export_body),
                    )
                    .child(
                        div()
                            .w_full()
                            .p_2p5()
                            .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                            .child(scorecard_body),
                    ),
            )
            .into_any_element();
    }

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
                .child(scorecard_body),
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
                .child(export_body),
        )
        .into_any_element()
}

fn stat_box(label: &str, value: usize, fg: gpui_kit::Hsla, pal: &DesktopPalette) -> AnyElement {
    v_flex()
        .flex_1()
        .py_1p5()
        .px_2()
        .gap_0p5()
        .border_l_2()
        .border_color(fg.opacity(0.55))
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
