//! Pinned right-hand Module Configurator Inspector for Settings -> Modules.
//!
//! Surfaces full module metadata, 4-layer inheritance provenance (`Default -> Global -> Project -> Session`),
//! interactive per-module capability switches (e.g. M11 Subagent <-> Leader messaging & ACP hard steering),
//! and a live effective TOML snippet preview.

use super::super::*;
use super::modules_row::module_icon;
use crate::domain::{
    ModuleKvImpact, ModuleScope, ModuleValueOrigin, ResolvedModuleOptionState, ResolvedModuleState,
};

fn layer_state_label(val: Option<bool>, locale: Locale) -> &'static str {
    match val {
        Some(true) => tr(locale, "On", "开启"),
        Some(false) => tr(locale, "Off", "关闭"),
        None => tr(locale, "Inherit", "继承"),
    }
}

fn render_provenance_cell(
    label: &str,
    value: &str,
    highlighted: bool,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .px_2()
        .py_1p5()
        .gap_0p5()
        .rounded_md()
        .bg(if highlighted {
            palette.accent_soft
        } else {
            palette.bg_surface
        })
        .border_1()
        .border_color(if highlighted {
            palette.accent.opacity(0.35)
        } else {
            palette.border_subtle
        })
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .font_weight(if highlighted {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::MEDIUM
                })
                .text_color(if highlighted {
                    palette.accent
                } else {
                    palette.text_primary
                })
                .child(value.to_owned()),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_option_card(
    app_state: &Entity<AppState>,
    opt: ResolvedModuleOptionState,
    scope: ModuleScope,
    target_project_id: Option<String>,
    target_thread_id: Option<String>,
    _parent_enabled: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let spec = opt.spec;
    let opt_key = spec.key;
    let is_ov = opt.is_overridden_in_scope;
    let prov_label = opt.origin.badge_for(scope, locale);

    let st_toggle = app_state.clone();
    let pid_toggle = target_project_id.clone();
    let tid_toggle = target_thread_id.clone();

    let st_reset = app_state.clone();
    let pid_reset = target_project_id;
    let tid_reset = target_thread_id;

    v_flex()
        .id(ElementId::Name(format!("set-mod-opt-row-{opt_key}").into()))
        .w_full()
        .min_w_0()
        .py_2p5()
        .gap_1p5()
        .map(|s| crate::ui::controls::style_flat_section(s, &pal))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .justify_between()
                .gap_2p5()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_primary)
                                        .child(spec.title_for(locale)),
                                )
                                .when(is_ov, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(pal.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(pal.accent)
                                            .child(format!("· {prov_label}")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .line_height(gpui_kit::relative(1.45))
                                .text_color(pal.text_muted)
                                .child(spec.desc_for(locale)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .when(is_ov, |row| {
                            row.child(
                                icon_button(
                                    ElementId::Name(
                                        format!("set-mod-opt-reset-{opt_key}").into(),
                                    ),
                                    LucideIcon::RotateCcw,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(
                                    locale,
                                    "Restore inherited option",
                                    "恢复继承默认值",
                                ))
                                .on_click(move |_, _, cx| {
                                    let p_ref = pid_reset.clone();
                                    let t_ref = tid_reset.clone();
                                    st_reset.update(cx, |s, cx| {
                                        s.store.clear_module_option_override(
                                            scope,
                                            p_ref.as_deref(),
                                            t_ref.as_deref(),
                                            opt_key,
                                        );
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            div()
                                .id(ElementId::Name(
                                    format!("set-mod-opt-sw-hit-{opt_key}").into(),
                                ))
                                .flex_shrink_0()
                                .pt(px(1.0))
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("set-mod-opt-sw-{opt_key}").into(),
                                    ))
                                    .checked(opt.effective)
                                    .on_change(move |_, _, cx| {
                                        let p_ref = pid_toggle.clone();
                                        let t_ref = tid_toggle.clone();
                                        st_toggle.update(cx, |s, cx| {
                                            s.store.toggle_module_option_override(
                                                scope,
                                                p_ref.as_deref(),
                                                t_ref.as_deref(),
                                                opt_key,
                                            );
                                            cx.notify();
                                        });
                                    }),
                                )
                                .test_support(),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}

fn format_toml_preview(mod_id: &str, options: &[ResolvedModuleOptionState]) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let mut lines = vec![format!("[plugins.config.{mod_id}]")];
    for opt in options {
        lines.push(format!("{} = {}", opt.spec.toml_key, opt.effective));
    }
    Some(lines.join("\n"))
}

/// Full-height pinned right-hand inspector rendered alongside the Modules list when a module is selected.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_module_inspector(
    app_state: &Entity<AppState>,
    state: ResolvedModuleState,
    options: Vec<ResolvedModuleOptionState>,
    baseline_label: &str,
    scope: ModuleScope,
    target_project_id: Option<String>,
    target_thread_id: Option<String>,
    inspector_w: gpui_kit::Pixels,
    locale: Locale,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let spec = state.spec;
    let mod_id = spec.id;
    let is_safety_off = mod_id == "m10_safety_guard" && !state.effective;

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

    let default_str = if state.baseline_default {
        tr(locale, "On", "开启")
    } else {
        tr(locale, "Off", "关闭")
    };
    let options_len = options.len();
    let overridden_opt_count = options.iter().filter(|o| o.is_overridden_in_scope).count();
    let toml_preview = format_toml_preview(mod_id, &options);

    let st_close = app_state.clone();
    let st_master_toggle = app_state.clone();
    let pid_master = target_project_id.clone();
    let tid_master = target_thread_id.clone();

    let st_reset_opts = app_state.clone();
    let pid_reset_opts = target_project_id.clone();
    let tid_reset_opts = target_thread_id.clone();

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id(ElementId::Name(format!("set-mod-detail-{mod_id}").into()))
            .w(inspector_w)
            .h_full()
            .flex_shrink_0()
            .bg(pal.bg_sidebar)
            .border_l_1()
            .border_color(pal.border_subtle),
        false,
        true,
        window,
        cx,
    )
        // Pinned Header
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2p5()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2p5()
                        .child(
                            div()
                                .w(px(30.0))
                                .h(px(30.0))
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
                                        .size(pal.icon(14.5))
                                        .text_color(tile_fg),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(pal.bg_code_inline)
                                                .font_family(pal.mono_font_family)
                                                .text_size(pal.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(pal.text_primary)
                                                .child(spec.code),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(pal.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(pal.text_primary)
                                                .child(spec.title_for(locale)),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!(
                                            "{} · {}",
                                            spec.durability.short_label_for(locale),
                                            match spec.kv_impact {
                                                ModuleKvImpact::Live => {
                                                    tr(locale, "Live", "热生效")
                                                }
                                                ModuleKvImpact::ResetPrefix => {
                                                    tr(locale, "Resets prefix", "切换时重建前缀")
                                                }
                                            }
                                        )),
                                ),
                        ),
                )
                .child(
                    icon_button(
                        "set-mod-inspector-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.store.modules_expanded_id = None;
                            cx.notify();
                        });
                    }),
                ),
        )
        // Scrollable Inspector Body
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .p_4()
                .gap_4()
                .overflow_y_scrollbar()
                .id("set-mod-inspector-scroll")
                // 1. Overview & Master Switch
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .line_height(gpui_kit::relative(1.5))
                                .text_color(pal.text_secondary)
                                .child(spec.detail_for(locale)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_2p5()
                                .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(pal.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(pal.text_primary)
                                                .child(tr(
                                                    locale,
                                                    "Enable Module",
                                                    "启用该模块",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "当前作用层：{} · {}",
                                                        scope.label_for(locale),
                                                        state.origin.badge_for(scope, locale)
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "Scope: {} · {}",
                                                        scope.label_for(locale),
                                                        state.origin.badge_for(scope, locale)
                                                    ),
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("set-mod-insp-sw-hit-{mod_id}").into(),
                                        ))
                                        .child(
                                            Switch::new(ElementId::Name(
                                                format!("set-mod-insp-sw-{mod_id}").into(),
                                            ))
                                            .checked(state.effective)
                                            .on_change(move |_, _, cx| {
                                                let p_ref = pid_master.clone();
                                                let t_ref = tid_master.clone();
                                                st_master_toggle.update(cx, |s, cx| {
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
                                ),
                        )
                        // 4-Layer Provenance Grid
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .child(render_provenance_cell(
                                    baseline_label,
                                    default_str,
                                    state.origin == ModuleValueOrigin::Default,
                                    palette,
                                ))
                                .child(render_provenance_cell(
                                    tr(locale, "Global", "全局"),
                                    layer_state_label(state.global_override, locale),
                                    state.origin == ModuleValueOrigin::Global,
                                    palette,
                                ))
                                .child(render_provenance_cell(
                                    tr(locale, "Project", "项目"),
                                    layer_state_label(state.project_override, locale),
                                    state.origin == ModuleValueOrigin::Project,
                                    palette,
                                ))
                                .child(render_provenance_cell(
                                    tr(locale, "Session", "会话"),
                                    layer_state_label(state.session_override, locale),
                                    state.origin == ModuleValueOrigin::Session,
                                    palette,
                                )),
                        ),
                )
                // 2. Module Capabilities & Parameters
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(LucideIcon::SlidersHorizontal)
                                                .size(pal.icon(13.0))
                                                .text_color(pal.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(pal.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(pal.text_primary)
                                                .child(tr(
                                                    locale,
                                                    "Parameters",
                                                    "参数",
                                                )),
                                        )
                                        .when(options_len > 0, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(pal.bg_code_inline)
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.text_muted)
                                                    .child(format!("{options_len}")),
                                            )
                                        }),
                                )
                                .when(overridden_opt_count > 0, |row| {
                                    row.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("set-mod-opt-reset-all-{mod_id}").into(),
                                            ),
                                            tr(locale, "Reset options", "重置参数"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::RotateCcw))
                                        .on_click(move |_, _, cx| {
                                            let p_ref = pid_reset_opts.clone();
                                            let t_ref = tid_reset_opts.clone();
                                            st_reset_opts.update(cx, |s, cx| {
                                                s.store.clear_module_all_option_overrides(
                                                    scope,
                                                    p_ref.as_deref(),
                                                    t_ref.as_deref(),
                                                    mod_id,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                        )
                        .when(!state.effective && options_len > 0, |col| {
                            col.child(
                                h_flex()
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .gap_2()
                                    .items_start()
                                    .rounded_lg()
                                    .bg(pal.warning_soft)
                                    .border_1()
                                    .border_color(pal.warning.opacity(0.32))
                                    .child(
                                        Icon::new(LucideIcon::Info)
                                            .size(pal.icon(13.0))
                                            .text_color(pal.warning),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(pal.fonts.micro)
                                            .line_height(gpui_kit::relative(1.4))
                                            .text_color(pal.text_primary)
                                            .child(tr(
                                                locale,
                                                "Module is currently off. Option edits are saved immediately and apply once the module is enabled.",
                                                "主模块当前未开启；以下参数修改仍会立即保存，并在开启模块后生效。",
                                            )),
                                    ),
                            )
                        })
                        .when(options.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .px_3()
                                    .py_3()
                                    .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                                    .text_size(pal.fonts.micro)
                                    .line_height(gpui_kit::relative(1.45))
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "This module uses a single on/off switch here. Advanced fields can still be customized in .qioqio/profile.toml.",
                                        "该模块在面板中仅需主开关控制，其余底层参数可在 .qioqio/profile.toml 中按需调整。",
                                    )),
                            )
                        })
                        .children(options.into_iter().map(|opt| {
                            render_option_card(
                                app_state,
                                opt,
                                scope,
                                target_project_id.clone(),
                                target_thread_id.clone(),
                                state.effective,
                                locale,
                                palette,
                            )
                        })),
                )
                // 2.5 Native GPUI Live Inspector for M15 Local Fact Cloud & M16 Asset Space
                .when(spec.id == "m15_fact_cloud", |col| {
                    col.child(super::fact_cloud_inspector::render_fact_cloud_live_section(
                        app_state, locale, palette,
                    ))
                })
                .when(spec.id == "m16_asset_space", |col| {
                    col.child(
                        super::asset_space_inspector::render_asset_space_live_section(
                            app_state, locale, palette, cx,
                        ),
                    )
                })
                // 3. Technical Specs & Effective TOML Preview
                .child(
                    v_flex()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(pal.border_subtle)
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(tr(locale, "Durability / Cache", "分层与缓存影响")),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_secondary)
                                        .child(format!(
                                            "{} · {}",
                                            spec.durability.short_label_for(locale),
                                            match spec.kv_impact {
                                                ModuleKvImpact::Live => {
                                                    tr(locale, "KV-Safe Live", "热生效")
                                                }
                                                ModuleKvImpact::ResetPrefix => {
                                                    tr(locale, "Resets Prefix", "重建前缀")
                                                }
                                            }
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(tr(locale, "Module ID", "模块标识")),
                                )
                                .child(
                                    div()
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(spec.id),
                                ),
                        )
                        .when_some(toml_preview, |col, preview| {
                            col.child(
                                v_flex()
                                    .w_full()
                                    .px_3()
                                    .py_2p5()
                                    .gap_1()
                                    .rounded_lg()
                                    .bg(pal.bg_canvas)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .child(
                                        div()
                                            .text_size(pal.fonts.micro)
                                            .text_color(pal.text_muted)
                                            .child(if state.effective {
                                                tr(
                                                    locale,
                                                    "Effective TOML Overlay",
                                                    "生效配置片段 (TOML)",
                                                )
                                            } else {
                                                tr(
                                                    locale,
                                                    "Saved options (module currently off)",
                                                    "已保存参数（当前模块未启用）",
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .min_w_0()
                                            .overflow_x_scrollbar()
                                            .id(ElementId::Name(
                                                format!("set-mod-toml-preview-{mod_id}").into(),
                                            ))
                                            .children(preview.lines().map(|line| {
                                                div()
                                                    .whitespace_nowrap()
                                                    .font_family(pal.mono_font_family)
                                                    .text_size(pal.fonts.micro)
                                                    .line_height(gpui_kit::relative(1.5))
                                                    .text_color(pal.text_secondary)
                                                    .child(line.to_owned())
                                            })),
                                    ),
                            )
                        }),
                ),
        )
        .test_support()
        .into_any_element()
}
