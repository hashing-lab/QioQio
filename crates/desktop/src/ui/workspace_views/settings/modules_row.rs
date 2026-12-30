use super::super::*;
use crate::domain::{ModuleKvImpact, ModuleScope, ResolvedModuleState};

#[must_use]
pub(crate) fn module_icon(module_id: &str) -> LucideIcon {
    match module_id {
        "m01_exact_search" => LucideIcon::Search,
        "m02_progressive_skills" => LucideIcon::FileText,
        "m03_deferred_tools" => LucideIcon::Layers,
        "m04_state_blackboard" => LucideIcon::Database,
        "m05_context_hygiene" => LucideIcon::Minimize2,
        "m06_sandbox_isolation" => LucideIcon::Lock,
        "m07_deterministic_verifier" => LucideIcon::CircleCheck,
        "m08_clean_critic" => LucideIcon::Eye,
        "m09_model_router" => LucideIcon::Cpu,
        "m10_safety_guard" => LucideIcon::Shield,
        "m11_multi_agent_orchestrator" => LucideIcon::GitFork,
        "m12_temporary_scaffolds" => LucideIcon::Clock,
        "m13_output_compressor" => LucideIcon::Minimize2,
        "m14_frontier_ledger" => LucideIcon::Compass,
        "m15_fact_cloud" => LucideIcon::Globe,
        "m16_asset_space" => LucideIcon::Layers,
        "m17_radix_control" => LucideIcon::Activity,
        "m18_pyrit_redteam" => LucideIcon::Flame,
        _ => LucideIcon::Blocks,
    }
}

fn format_options_badge(total: usize, overridden: usize, locale: Locale) -> String {
    let unit = if total == 1 { "opt" } else { "opts" };
    match (locale, overridden) {
        (Locale::ZhCn, 0) => format!("{total} 项配置"),
        (Locale::ZhCn, n) => format!("{total} 项 · {n} 覆写"),
        (Locale::EnUs, 0) => format!("{total} {unit}"),
        (Locale::EnUs, n) => format!("{total} {unit} · {n}"),
    }
}

/// Shared flat hairline row renderer used by both Settings → Modules and the sidebar quick popup.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_module_row(
    app_state: &Entity<AppState>,
    id_prefix: &str,
    state: ResolvedModuleState,
    option_counts: (usize, usize),
    scope: ModuleScope,
    target_project_id: Option<String>,
    target_thread_id: Option<String>,
    expanded: bool,
    allow_expand: bool,
    is_last: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let spec = state.spec;
    let mod_id = spec.id;
    let (total_options, overridden_options) = option_counts;
    let is_safety_off = mod_id == "m10_safety_guard" && !state.effective;
    let is_selected = allow_expand && expanded;

    let (tile_bg, tile_fg, tile_border) = if state.effective {
        match mod_id {
            "m10_safety_guard" => (pal.success_soft, pal.success, pal.success.opacity(0.28)),
            "m12_temporary_scaffolds" => (pal.warning_soft, pal.warning, pal.warning.opacity(0.32)),
            _ => (pal.accent_soft, pal.accent, pal.accent.opacity(0.26)),
        }
    } else if is_safety_off {
        (pal.danger_soft, pal.danger, pal.danger.opacity(0.32))
    } else {
        (pal.bg_surface, pal.text_muted, pal.border_subtle)
    };

    let provenance_label = state.origin.badge_for(scope, locale);
    let is_local_override = state.is_overridden_in_scope;

    let st_toggle = app_state.clone();
    let pid_toggle = target_project_id.clone();
    let tid_toggle = target_thread_id.clone();

    let st_reset = app_state.clone();
    let pid_reset = target_project_id;
    let tid_reset = target_thread_id;

    let st_expand = app_state.clone();

    let info_body = h_flex()
        .id(ElementId::Name(format!("{id_prefix}-info-{mod_id}").into()))
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_3()
        .when(allow_expand, |el| {
            el.cursor_pointer().on_click(move |_, _, cx| {
                st_expand.update(cx, |s, cx| {
                    if s.store.modules_expanded_id.as_deref() == Some(mod_id) {
                        s.store.modules_expanded_id = None;
                    } else {
                        s.store.modules_expanded_id = Some(mod_id.to_owned());
                    }
                    cx.notify();
                });
            })
        })
        .child(
            div()
                .w(px(34.0))
                .h(px(34.0))
                .flex_shrink_0()
                .rounded_lg()
                .bg(tile_bg)
                .border_1()
                .border_color(tile_border)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(module_icon(mod_id))
                        .size(pal.icon(15.5))
                        .text_color(tile_fg),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.5))
                                .rounded_sm()
                                .bg(pal.bg_code_inline)
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(if state.effective {
                                    pal.text_primary
                                } else {
                                    pal.text_muted
                                })
                                .child(spec.code),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(pal.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(if state.effective {
                                    pal.text_primary
                                } else {
                                    pal.text_secondary
                                })
                                .child(spec.title_for(locale)),
                        )
                        .when(spec.kv_impact == ModuleKvImpact::ResetPrefix, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(pal.bg_row_hover)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(locale, "Prefix", "重建前缀")),
                            )
                        })
                        .when(is_safety_off, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(pal.danger_soft)
                                    .text_size(pal.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(pal.danger)
                                    .child(tr(locale, "Safety off", "安全护栏已关闭")),
                            )
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(pal.fonts.xs)
                        .text_color(pal.text_muted)
                        .child(spec.desc_for(locale)),
                ),
        )
        .when(allow_expand && total_options > 0, |row| {
            let has_opt_ov = overridden_options > 0;
            row.child(
                h_flex()
                    .id(ElementId::Name(format!("{id_prefix}-opts-{mod_id}").into()))
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(2.0))
                    .rounded_md()
                    .bg(if has_opt_ov || is_selected {
                        pal.accent_soft
                    } else {
                        pal.bg_canvas
                    })
                    .border_1()
                    .border_color(if has_opt_ov || is_selected {
                        pal.accent.opacity(0.32)
                    } else {
                        pal.border_subtle
                    })
                    .child(
                        Icon::new(LucideIcon::SlidersHorizontal)
                            .size(pal.icon(11.0))
                            .text_color(if has_opt_ov || is_selected {
                                pal.accent
                            } else {
                                pal.text_muted
                            }),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(pal.fonts.micro)
                            .font_weight(if has_opt_ov || is_selected {
                                gpui_kit::FontWeight::MEDIUM
                            } else {
                                gpui_kit::FontWeight::NORMAL
                            })
                            .text_color(if has_opt_ov || is_selected {
                                pal.accent
                            } else {
                                pal.text_secondary
                            })
                            .child(format_options_badge(
                                total_options,
                                overridden_options,
                                locale,
                            )),
                    )
                    .test_support(),
            )
        })
        .when(allow_expand, |row| {
            row.child(
                Icon::new(LucideIcon::ChevronRight)
                    .size(pal.icon(13.5))
                    .text_color(if is_selected {
                        pal.accent
                    } else {
                        pal.text_muted.opacity(0.65)
                    }),
            )
        })
        .test_support();

    let reset_slot: AnyElement = if is_local_override {
        icon_button(
            ElementId::Name(format!("{id_prefix}-reset-{mod_id}").into()),
            LucideIcon::RotateCcw,
            ControlSize::Compact,
            palette,
        )
        .tooltip(tr(
            locale,
            "Restore inherited value",
            "恢复继承默认值",
        ))
        .on_click(move |_, _, cx| {
            let p_ref = pid_reset.clone();
            let t_ref = tid_reset.clone();
            st_reset.update(cx, |s, cx| {
                s.store.clear_module_override(
                    scope,
                    p_ref.as_deref(),
                    t_ref.as_deref(),
                    mod_id,
                );
                cx.notify();
            });
        })
        .into_any_element()
    } else {
        div()
            .w(pal.controls.compact_h)
            .h(pal.controls.compact_h)
            .flex_shrink_0()
            .into_any_element()
    };

    let controls_cluster = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .child(
            div()
                .id(ElementId::Name(format!("{id_prefix}-prov-{mod_id}").into()))
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .bg(if is_local_override {
                    pal.accent_soft
                } else {
                    gpui_kit::transparent_black()
                })
                .border_1()
                .border_color(if is_local_override {
                    pal.accent.opacity(0.28)
                } else {
                    pal.border_subtle
                })
                .text_size(pal.fonts.micro)
                .font_weight(if is_local_override {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if is_local_override {
                    pal.accent
                } else {
                    pal.text_muted
                })
                .child(provenance_label)
                .test_support(),
        )
        .child(reset_slot)
        .child(
            div()
                .id(ElementId::Name(
                    format!("{id_prefix}-sw-hit-{mod_id}").into(),
                ))
                .flex_shrink_0()
                .child(
                    Switch::new(ElementId::Name(
                        format!("{id_prefix}-sw-{mod_id}").into(),
                    ))
                    .checked(state.effective)
                    .on_change(move |_, _, cx| {
                        let p_ref = pid_toggle.clone();
                        let t_ref = tid_toggle.clone();
                        st_toggle.update(cx, |s, cx| {
                            s.store.toggle_module_override(
                                scope,
                                p_ref.as_deref(),
                                t_ref.as_deref(),
                                mod_id,
                            );
                            cx.notify();
                        });
                    }),
                )
                .test_support(),
        );

    v_flex()
        .id(ElementId::Name(format!("{id_prefix}-row-{mod_id}").into()))
        .w_full()
        .min_w_0()
        .when(!is_last, |r| {
            r.border_b_1().border_color(pal.border_subtle)
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .py_3()
                .px_2()
                .gap_3()
                .items_center()
                .justify_between()
                .rounded_lg()
                .when(is_selected, |row| {
                    row.bg(pal.bg_row_active)
                        .border_1()
                        .border_color(pal.accent.opacity(0.28))
                })
                .hover(move |s| {
                    if is_selected {
                        s
                    } else {
                        s.bg(pal.bg_row_hover.opacity(0.5))
                    }
                })
                .child(info_body)
                .child(controls_cluster),
        )
        .test_support()
        .into_any_element()
}
