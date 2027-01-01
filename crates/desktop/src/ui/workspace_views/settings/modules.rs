use super::super::*;
use super::modules_inspector::render_module_inspector;
use super::modules_pickers::{
    build_modules_preset_picker, build_modules_project_picker, build_modules_session_picker,
};
use super::modules_row::render_module_row;
use crate::domain::{
    HOT_PLUG_MODULES, ModuleDurability, ModuleFilter, ModuleScope, ResolvedModuleState,
    count_module_option_overrides_for_module, count_scope_option_overrides,
    count_scope_override_deltas, module_options_for,
};
use crate::state::ModulesPopover;

fn format_scope_label(base: &str, overrides_count: usize) -> gpui_kit::SharedString {
    if overrides_count > 0 {
        format!("{base} · {overrides_count}").into()
    } else {
        base.to_owned().into()
    }
}

fn format_delta_paren(added: usize, removed: usize, opt_count: usize, locale: Locale) -> String {
    let mod_part = match (added, removed) {
        (0, 0) => None,
        (a, 0) => Some(format!("+{a}")),
        (0, r) => Some(format!("-{r}")),
        (a, r) => Some(format!("+{a}/-{r}")),
    };
    let opt_part = if opt_count > 0 {
        Some(match locale {
            Locale::ZhCn => format!("{opt_count} 项参数"),
            Locale::EnUs => format!("{opt_count} opt"),
        })
    } else {
        None
    };
    match (mod_part, opt_part) {
        (None, None) => tr(locale, "inherit", "继承").to_owned(),
        (Some(m), None) => m,
        (None, Some(o)) => o,
        (Some(m), Some(o)) => format!("{m} · {o}"),
    }
}

pub(super) fn render_settings_modules_tab(
    app_state: &Entity<AppState>,
    modules_search: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;
    let (compact_pad_x, inspector_w, _) =
        responsive_master_detail_metrics(window, store.sidebar_open);
    let vp_w = f32::from(window.viewport_size().width);

    let scope = store.modules_scope;
    let target_project_id = store.effective_modules_target_project_id();
    let target_thread_id = store.effective_modules_target_thread_id();
    let selected_thread = target_thread_id
        .as_deref()
        .and_then(|tid| store.threads.iter().find(|t| t.id == tid))
        .cloned();
    let effective_project_for_chain = match scope {
        ModuleScope::Session => selected_thread
            .as_ref()
            .map(|t| t.project_id.clone())
            .or_else(|| target_project_id.clone()),
        ModuleScope::Global | ModuleScope::Project => target_project_id.clone(),
    };
    let selected_project = effective_project_for_chain
        .as_deref()
        .and_then(|pid| store.projects.iter().find(|p| p.id == pid))
        .cloned();

    let baseline = store.modules_baseline_for_context(
        scope,
        target_project_id.as_deref(),
        target_thread_id.as_deref(),
    );
    let baseline_chain_label = baseline.chain_label(locale);
    let baseline_inspector_label = baseline.inspector_cell_label(locale);
    let resolved = store.resolve_modules_for_context(
        scope,
        target_project_id.as_deref(),
        target_thread_id.as_deref(),
    );
    let enabled_total = resolved.iter().filter(|m| m.effective).count();
    let (g_add, g_rem) = count_scope_override_deltas(&store.config.module_overrides);
    let (p_add, p_rem) = selected_project
        .as_ref()
        .map(|p| count_scope_override_deltas(&p.module_overrides))
        .unwrap_or((0, 0));
    let (s_add, s_rem) = selected_thread
        .as_ref()
        .map(|t| count_scope_override_deltas(&t.module_overrides))
        .unwrap_or((0, 0));

    let g_opt_cnt = count_scope_option_overrides(&store.config.module_option_overrides);
    let p_opt_cnt = selected_project
        .as_ref()
        .map(|p| count_scope_option_overrides(&p.module_option_overrides))
        .unwrap_or(0);
    let s_opt_cnt = selected_thread
        .as_ref()
        .map(|t| count_scope_option_overrides(&t.module_option_overrides))
        .unwrap_or(0);

    let g_cnt = g_add + g_rem + g_opt_cnt;
    let p_cnt = p_add + p_rem + p_opt_cnt;
    let s_cnt = s_add + s_rem + s_opt_cnt;

    let current_scope_opt_map = match scope {
        ModuleScope::Global => Some(&store.config.module_option_overrides),
        ModuleScope::Project => selected_project.as_ref().map(|p| &p.module_option_overrides),
        ModuleScope::Session => selected_thread.as_ref().map(|t| &t.module_option_overrides),
    };
    let option_ov_for = |mod_id: &str| -> usize {
        current_scope_opt_map
            .map(|m| count_module_option_overrides_for_module(mod_id, m))
            .unwrap_or(0)
    };
    let overridden_in_scope = resolved
        .iter()
        .filter(|m| m.is_overridden_in_scope || option_ov_for(m.spec.id) > 0)
        .count();
    let scope_option_overrides = match scope {
        ModuleScope::Global => g_opt_cnt,
        ModuleScope::Project => p_opt_cnt,
        ModuleScope::Session => s_opt_cnt,
    };

    let filter = store.modules_filter;
    let only_overridden = store.modules_only_overridden;
    let query_lower = store.modules_search_query.trim().to_ascii_lowercase();
    let expanded_id = store.modules_expanded_id.clone();
    let selected_inspector = expanded_id
        .as_deref()
        .and_then(|id| resolved.iter().copied().find(|m| m.spec.id == id));
    let session_missing = scope == ModuleScope::Session && selected_thread.is_none();
    let has_inspector = !session_missing && selected_inspector.is_some();
    let active_popover = store.modules_active_popover;
    let adaptive_routing = store.config.adaptive_plugin_routing;
    let project_has_disk_dir = selected_project
        .as_ref()
        .is_some_and(|p| store.project_has_local_dir(&p.id));
    let session_is_external_acp = scope == ModuleScope::Session
        && selected_thread
            .as_ref()
            .is_some_and(|t| t.agent_backend != AgentBackend::Native);

    let filtered: Vec<ResolvedModuleState> = resolved
        .iter()
        .copied()
        .filter(|m| filter.matches(m.spec.durability))
        .filter(|m| !only_overridden || m.is_overridden_in_scope || option_ov_for(m.spec.id) > 0)
        .filter(|m| m.spec.matches_query(&query_lower))
        .collect();

    let st_scope = app_state.clone();
    let st_reset_scope = app_state.clone();
    let st_filter = app_state.clone();
    let st_only_ov = app_state.clone();
    let st_clear_filters = app_state.clone();
    let st_adaptive = app_state.clone();

    let reset_pid = target_project_id.clone();
    let reset_tid = target_thread_id.clone();

    let chain_node = |node_scope: Option<ModuleScope>,
                      label: String,
                      active: bool,
                      has_changes: bool|
     -> AnyElement {
        let st_jump = app_state.clone();
        let el = div()
            .px_2()
            .py(px(2.0))
            .rounded_md()
            .text_size(pal.fonts.micro)
            .font_weight(if active {
                gpui_kit::FontWeight::SEMIBOLD
            } else {
                gpui_kit::FontWeight::NORMAL
            })
            .bg(if active {
                pal.accent_soft
            } else {
                gpui_kit::transparent_black()
            })
            .text_color(if active {
                pal.accent
            } else if has_changes {
                pal.text_primary
            } else {
                pal.text_muted
            })
            .child(label);

        if let Some(target_sc) = node_scope {
            el.id(ElementId::Name(
                format!("set-modules-chain-{}", target_sc.index()).into(),
            ))
            .cursor_pointer()
            .hover(move |s| s.bg(pal.bg_row_hover))
            .on_click(move |_, _, cx| {
                st_jump.update(cx, |s, cx| {
                    s.store.modules_scope = target_sc;
                    s.store.modules_active_popover = None;
                    cx.notify();
                });
            })
            .test_support()
            .into_any_element()
        } else {
            el.into_any_element()
        }
    };

    let proj_chain_name = selected_project
        .as_ref()
        .map(|p| p.name.as_str())
        .unwrap_or("—");
    let sess_chain_label = match locale {
        Locale::ZhCn => format!(
            "会话 ({})",
            format_delta_paren(s_add, s_rem, s_opt_cnt, locale)
        ),
        Locale::EnUs => format!(
            "Session ({})",
            format_delta_paren(s_add, s_rem, s_opt_cnt, locale)
        ),
    };

    let status_dot_color = if session_is_external_acp {
        pal.warning
    } else if overridden_in_scope > 0 || g_cnt > 0 || p_cnt > 0 || s_cnt > 0 {
        pal.success
    } else {
        pal.text_muted
    };
    let status_hint = if session_is_external_acp {
        tr(
            locale,
            "External ACP agent (outer-loop M05/M15/M16/M17 active)",
            "外部 ACP 代理（外环 M05/M15/M16/M17 仍生效）",
        )
    } else if scope == ModuleScope::Project && project_has_disk_dir {
        tr(
            locale,
            "Auto-syncs .qioqio/profile.toml",
            "自动写入 .qioqio/profile.toml",
        )
    } else {
        tr(locale, "Applies on next turn", "下轮对话自动生效")
    };

    let left_pane_content = v_flex()
        .gap_5()
        // 1. Header row
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_end()
                .gap_4()
                .flex_wrap()
                .child(
                    v_flex().flex_1().min_w_0().child(flat_section_heading(
                        tr(locale, "Modules", "模块"),
                        Some(tr(
                            locale,
                            "Manage M01–M18 modules with Global → Project → Session inheritance. Select a module to inspect or tune options.",
                            "按全局 → 项目 → 会话三层继承管理 M01–M18 模块；点击任意模块可在右侧面板调整参数。",
                        )),
                        palette,
                    )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(build_modules_preset_picker(
                            app_state,
                            scope,
                            target_project_id.clone(),
                            target_thread_id.clone(),
                            active_popover == Some(ModulesPopover::Preset),
                            session_missing,
                            locale,
                            palette,
                        ))
                        .child(
                            action_button(
                                "set-modules-reset-scope",
                                tr(locale, "Reset scope", "重置本层"),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::RotateCcw))
                            .disabled(
                                (overridden_in_scope == 0 && scope_option_overrides == 0)
                                    || session_missing,
                            )
                            .on_click(move |_, _, cx| {
                                let p_ref = reset_pid.clone();
                                let t_ref = reset_tid.clone();
                                st_reset_scope.update(cx, |s, cx| {
                                    s.store.clear_scope_module_overrides(
                                        scope,
                                        p_ref.as_deref(),
                                        t_ref.as_deref(),
                                    );
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // 2. Scope Studio Panel
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px_4()
                        .py_3()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .child(segmented_control(
                            "set-modules-scope-seg",
                            vec![
                                SegmentedOption {
                                    id: ElementId::Name("set-modules-scope-global".into()),
                                    label: format_scope_label(
                                        ModuleScope::Global.label_for(locale),
                                        g_cnt,
                                    ),
                                    icon: Some(LucideIcon::Globe),
                                },
                                SegmentedOption {
                                    id: ElementId::Name("set-modules-scope-project".into()),
                                    label: format_scope_label(
                                        ModuleScope::Project.label_for(locale),
                                        p_cnt,
                                    ),
                                    icon: Some(LucideIcon::Folder),
                                },
                                SegmentedOption {
                                    id: ElementId::Name("set-modules-scope-session".into()),
                                    label: format_scope_label(
                                        ModuleScope::Session.label_for(locale),
                                        s_cnt,
                                    ),
                                    icon: Some(LucideIcon::MessageSquare),
                                },
                            ],
                            scope.index(),
                            ControlSize::Default,
                            palette,
                            move |idx, _, cx| {
                                st_scope.update(cx, |s, cx| {
                                    s.store.modules_scope = ModuleScope::from_index(idx);
                                    s.store.modules_active_popover = None;
                                    cx.notify();
                                });
                            },
                        ))
                        .child(match scope {
                            ModuleScope::Global => h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .text_color(pal.text_muted)
                                        .child(tr(
                                            locale,
                                            "Baseline for all projects & sessions",
                                            "作为所有项目与会话的默认基线",
                                        )),
                                )
                                .into_any_element(),
                            ModuleScope::Project => build_modules_project_picker(
                                app_state,
                                target_project_id.as_deref(),
                                active_popover == Some(ModulesPopover::Project),
                                locale,
                                palette,
                                cx,
                            ),
                            ModuleScope::Session => build_modules_session_picker(
                                app_state,
                                target_thread_id.as_deref(),
                                active_popover == Some(ModulesPopover::Session),
                                locale,
                                palette,
                                cx,
                            ),
                        }),
                )
                // Inheritance Chain Strip
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px_4()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .border_t_1()
                        .border_color(pal.border_subtle)
                        .bg(pal.bg_canvas.opacity(0.45))
                        .rounded_b_xl()
                        .child(
                            h_flex()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .flex_wrap()
                                .child(chain_node(
                                    None,
                                    baseline_chain_label,
                                    false,
                                    false,
                                ))
                                .child(
                                    Icon::new(LucideIcon::ChevronRight)
                                        .size(pal.icon(12.0))
                                        .text_color(pal.text_muted),
                                )
                                .child(chain_node(
                                    Some(ModuleScope::Global),
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "全局 ({})",
                                            format_delta_paren(g_add, g_rem, g_opt_cnt, locale)
                                        ),
                                        Locale::EnUs => format!(
                                            "Global ({})",
                                            format_delta_paren(g_add, g_rem, g_opt_cnt, locale)
                                        ),
                                    },
                                    scope == ModuleScope::Global,
                                    g_cnt > 0,
                                ))
                                .child(
                                    Icon::new(LucideIcon::ChevronRight)
                                        .size(pal.icon(12.0))
                                        .text_color(pal.text_muted),
                                )
                                .child(chain_node(
                                    Some(ModuleScope::Project),
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "项目: {proj_chain_name} ({})",
                                            format_delta_paren(p_add, p_rem, p_opt_cnt, locale)
                                        ),
                                        Locale::EnUs => format!(
                                            "Project: {proj_chain_name} ({})",
                                            format_delta_paren(p_add, p_rem, p_opt_cnt, locale)
                                        ),
                                    },
                                    scope == ModuleScope::Project,
                                    p_cnt > 0,
                                ))
                                .child(
                                    Icon::new(LucideIcon::ChevronRight)
                                        .size(pal.icon(12.0))
                                        .text_color(pal.text_muted),
                                )
                                .child(chain_node(
                                    Some(ModuleScope::Session),
                                    sess_chain_label,
                                    scope == ModuleScope::Session,
                                    s_cnt > 0,
                                )),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(px(6.5))
                                        .h(px(6.5))
                                        .rounded_full()
                                        .bg(status_dot_color),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_primary)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "{enabled_total} / {} 已启用",
                                                HOT_PLUG_MODULES.len()
                                            ),
                                            Locale::EnUs => format!(
                                                "{enabled_total} / {} active",
                                                HOT_PLUG_MODULES.len()
                                            ),
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!("· {status_hint}")),
                                ),
                        ),
                ),
        )
        // 3. Filter & Search Toolbar
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .flex_wrap()
                .child(segmented_control(
                    "set-modules-filter-seg",
                    ModuleFilter::ALL
                        .into_iter()
                        .map(|f| SegmentedOption {
                            id: ElementId::Name(format!("set-modules-flt-{}", f.index()).into()),
                            label: f.label_for(locale).into(),
                            icon: None,
                        })
                        .collect(),
                    filter.index(),
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        st_filter.update(cx, |s, cx| {
                            s.store.modules_filter = ModuleFilter::from_index(idx);
                            cx.notify();
                        });
                    },
                ))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(180.0))
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            h_flex()
                                .id("set-modules-only-overridden")
                                .cursor_pointer()
                                .h(pal.controls.compact_h)
                                .px_2p5()
                                .gap_1p5()
                                .items_center()
                                .rounded(pal.controls.radius_md)
                                .bg(if only_overridden {
                                    pal.accent_soft
                                } else {
                                    pal.bg_surface
                                })
                                .border_1()
                                .border_color(if only_overridden {
                                    pal.accent.opacity(0.4)
                                } else {
                                    pal.border_subtle
                                })
                                .hover(move |s| {
                                    if only_overridden {
                                        s
                                    } else {
                                        s.bg(pal.bg_row_hover)
                                    }
                                })
                                .on_click(move |_, _, cx| {
                                    st_only_ov.update(cx, |s, cx| {
                                        s.store.modules_only_overridden =
                                            !s.store.modules_only_overridden;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(if only_overridden {
                                            gpui_kit::FontWeight::MEDIUM
                                        } else {
                                            gpui_kit::FontWeight::NORMAL
                                        })
                                        .text_color(if only_overridden {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        })
                                        .child(match (locale, overridden_in_scope) {
                                            (Locale::ZhCn, 0) => "仅看覆写".to_owned(),
                                            (Locale::ZhCn, n) => format!("仅看覆写 ({n})"),
                                            (Locale::EnUs, 0) => "Overridden".to_owned(),
                                            (Locale::EnUs, n) => format!("Overridden ({n})"),
                                        }),
                                )
                                .test_support(),
                        )
                        .when_some(modules_search, |row, search_in| {
                            row.child(
                                div()
                                    .id("set-modules-search")
                                    .flex_1()
                                    .min_w(px(140.0))
                                    .max_w(px(260.0))
                                    .child(with_input_edit_context_menu(
                                        Input::new(search_in).small(),
                                        search_in,
                                        app_state,
                                    ))
                                    .test_support(),
                            )
                        }),
                ),
        )
        // 4. Empty Session guard OR Grouped Flat Module Lists
        .when(session_missing, |col| {
            col.child(
                v_flex()
                    .w_full()
                    .py_8()
                    .items_center()
                    .gap_2()
                    .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                    .child(
                        Icon::new(LucideIcon::MessageSquare)
                            .size(pal.icon(20.0))
                            .text_color(pal.text_muted),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .text_color(pal.text_secondary)
                            .child(tr(
                                locale,
                                "Create or select a thread first to configure session-scoped module overrides.",
                                "请先新建或选择一个对话，再为该会话单独覆盖模块配置。",
                            )),
                    ),
            )
        })
        .when(!session_missing && filtered.is_empty(), |col| {
            col.child(
                v_flex()
                    .w_full()
                    .py_8()
                    .items_center()
                    .gap_2p5()
                    .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .text_color(pal.text_muted)
                            .child(tr(
                                locale,
                                "No modules match the current filter.",
                                "当前筛选条件下没有匹配的模块。",
                            )),
                    )
                    .child({
                        let modules_search_clear = modules_search.cloned();
                        action_button(
                            "set-modules-clear-filters",
                            tr(locale, "Clear filters", "清除筛选"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, window, cx| {
                            if let Some(inp) = &modules_search_clear {
                                inp.update(cx, |i, cx| i.set_value("", window, cx));
                            }
                            st_clear_filters.update(cx, |s, cx| {
                                s.store.modules_filter = ModuleFilter::All;
                                s.store.modules_only_overridden = false;
                                s.store.modules_search_query.clear();
                                cx.notify();
                            });
                        })
                    }),
            )
        })
        .when(!session_missing && !filtered.is_empty(), |col| {
            col.children(ModuleDurability::ALL.into_iter().filter_map(|tier| {
                let tier_items: Vec<ResolvedModuleState> = filtered
                    .iter()
                    .copied()
                    .filter(|m| m.spec.durability == tier)
                    .collect();
                if tier_items.is_empty() {
                    return None;
                }
                let tier_enabled = tier_items.iter().filter(|m| m.effective).count();
                let tier_len = tier_items.len();
                let tier_pid = target_project_id.clone();
                let tier_tid = target_thread_id.clone();
                let exp_ref = expanded_id.clone();

                Some(
                    v_flex()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .w_full()
                                .px_1()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_secondary)
                                        .child(tier.label_for(locale)),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(match locale {
                                            Locale::ZhCn => {
                                                format!("{tier_enabled} / {tier_len} 已启用")
                                            }
                                            Locale::EnUs => {
                                                format!("{tier_enabled} / {tier_len} active")
                                            }
                                        }),
                                ),
                        )
                        .child(settings_group_card(palette).children(
                            tier_items.into_iter().enumerate().map(|(idx, st)| {
                                let is_last = idx + 1 == tier_len;
                                let is_exp = exp_ref.as_deref() == Some(st.spec.id);
                                let total_opts = module_options_for(st.spec.id).count();
                                let ov_opts = option_ov_for(st.spec.id);
                                render_module_row(
                                    app_state,
                                    "set-mod",
                                    st,
                                    (total_opts, ov_opts),
                                    scope,
                                    tier_pid.clone(),
                                    tier_tid.clone(),
                                    is_exp,
                                    true,
                                    is_last,
                                    locale,
                                    palette,
                                )
                            }),
                        )),
                )
            }))
        })
        // 5. Companion Runtime Routing section
        .child(
            v_flex()
                .gap_1p5()
                .pt_2()
                .child(
                    div()
                        .px_1()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_secondary)
                        .child(tr(locale, "Runtime Routing", "运行期调度")),
                )
                .child(
                    settings_group_card(palette).child(setting_toggle_row(
                        tr(
                            locale,
                            "Adaptive plugin loading",
                            "智能精简插件加载",
                        ),
                        tr(
                            locale,
                            "Skips heavy plugin hooks on lightweight read-only prompts while keeping safety guards and KV-cache prefixes intact.",
                            "在轻量只读提问时跳过重型插件钩子以提升响应速度，同时完整保留安全校验与缓存前缀。",
                        ),
                        "set-modules-adaptive-routing",
                        adaptive_routing,
                        palette,
                        move |val, cx| {
                            st_adaptive.update(cx, |s, cx| {
                                s.store.set_adaptive_plugin_routing(val);
                                cx.notify();
                            });
                        },
                    )),
                )
                .child(
                    div()
                        .px_1()
                        .pt_1()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(tr(
                            locale,
                            "Tip: Click any module row to configure its internal options in the right inspector, or right-click a session/project in the sidebar for quick toggles.",
                            "提示：点击任意模块行即可在右侧面板微调该模块的细分能力参数；在左侧栏右键会话或项目亦可弹出快捷配置浮窗。",
                        )),
                ),
        );

    let inspector_el = if has_inspector {
        selected_inspector.map(|st| {
            let options = store.resolve_module_options_for_context(
                st.spec.id,
                scope,
                target_project_id.as_deref(),
                target_thread_id.as_deref(),
            );
            render_module_inspector(
                app_state,
                st,
                options,
                &baseline_inspector_label,
                scope,
                target_project_id.clone(),
                target_thread_id.clone(),
                inspector_w,
                locale,
                palette,
                window,
                cx,
            )
        })
    } else {
        None
    };

    let master_pad_x = if vp_w < 1050.0 {
        compact_pad_x
    } else if has_inspector {
        px(28.0)
    } else {
        px(40.0)
    };

    h_flex()
        .id("set-modules-master-detail")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .items_stretch()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .px(master_pad_x)
                .py_8()
                .overflow_y_scrollbar()
                .id("settings-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_w(px(940.0))
                        .mx_auto()
                        .pb_16()
                        .child(left_pane_content),
                ),
        )
        .when_some(inspector_el, gpui_kit::ParentElement::child)
        .into_any_element()
}
