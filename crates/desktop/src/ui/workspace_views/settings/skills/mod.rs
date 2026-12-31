//! Master-Detail `Settings → Skill` page: local-first Global/Project/External skills,
//! Gateway-discovered skills, scope filters, search, inline enable/disable, and pinned Inspector.

mod add_modal;
mod inspector;

pub use add_modal::render_skill_add_modal;

use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::FontWeight;
use qioqio_profiles::capabilities::{
    CapabilitySourceKind, SkillEntry, SkillUpdateStatus,
};

use super::super::*;
use crate::state::{CapabilityScopeFilter, SkillAddTab};

fn matches_skill_query(query: &str, name: &str, desc: &str, source: &str, extra: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    name.to_ascii_lowercase().contains(query)
        || desc.to_ascii_lowercase().contains(query)
        || source.to_ascii_lowercase().contains(query)
        || extra.to_ascii_lowercase().contains(query)
}

fn matches_scope_filter(kind: &CapabilitySourceKind, filter: CapabilityScopeFilter) -> bool {
    match filter {
        CapabilityScopeFilter::All => true,
        CapabilityScopeFilter::Global => matches!(kind, CapabilitySourceKind::QioQioGlobal),
        CapabilityScopeFilter::Project => matches!(
            kind,
            CapabilitySourceKind::QioQioProject | CapabilitySourceKind::WorkspaceOther
        ),
        CapabilityScopeFilter::External => matches!(kind, CapabilitySourceKind::ExternalReadOnly),
    }
}

/// Builds the merged local/managed skill list, also preserving any directly-injected
/// `store.local_skills` entries (e.g. from unit tests) not yet in `capabilities_ui.skills`.
pub(crate) fn merged_local_skills(store: &crate::state::DesktopStore) -> Vec<SkillEntry> {
    let mut out = store.capabilities_ui.skills.clone();
    let existing_paths: HashSet<PathBuf> = out.iter().map(|s| s.path.clone()).collect();
    for ls in &store.local_skills {
        if existing_paths.contains(&ls.path) {
            continue;
        }
        let dir = ls
            .path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        out.push(SkillEntry {
            key: format!("local:{}:{}", ls.name, ls.path.display()),
            slug: ls.name.clone(),
            name: ls.name.clone(),
            description: ls.description.clone(),
            version: None,
            scope: None,
            source_kind: CapabilitySourceKind::WorkspaceOther,
            source_label: ls.source_label.clone(),
            read_only: true,
            enabled: true,
            path: ls.path.clone(),
            dir,
            content_hash: String::new(),
            has_references: false,
            has_scripts: false,
            extra_files: Vec::new(),
            upstream: None,
            shadowed_by: None,
        });
    }
    out
}

pub(crate) fn merged_local_skills_count(store: &crate::state::DesktopStore) -> usize {
    merged_local_skills(store).len()
}

/// Full-height Master-Detail `Settings → Skill` surface.
pub(in crate::ui::workspace_views::settings) fn render_settings_skills_tab(
    app_state: &Entity<AppState>,
    skills_search: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;
    let (pad_x, inspector_w, narrow_hide_empty) =
        responsive_master_detail_metrics(window, store.sidebar_open);

    let query_raw = store.skills_search_query.trim().to_owned();
    let query = query_raw.to_ascii_lowercase();
    let filtering = !query.is_empty();
    let scope_filter = store.capabilities_ui.skills_scope_filter;
    let checking_updates = store.capabilities_ui.skills_checking_updates;
    let update_statuses = store.capabilities_ui.skills_update_statuses.clone();

    let all_local = merged_local_skills(store);
    let total_local = all_local.len();
    let filtered_local: Vec<SkillEntry> = all_local
        .iter()
        .filter(|sk| matches_scope_filter(&sk.source_kind, scope_filter))
        .filter(|sk| {
            let path = sk.path.display().to_string();
            matches_skill_query(&query, &sk.name, &sk.description, &sk.source_label, &path)
        })
        .cloned()
        .collect();

    let all_gateway = store
        .live_capabilities
        .as_ref()
        .map(|c| c.skills.clone())
        .unwrap_or_default();
    let total_gateway = all_gateway.len();
    let filtered_gateway: Vec<_> = all_gateway
        .into_iter()
        .filter(|_| {
            matches!(
                scope_filter,
                CapabilityScopeFilter::All | CapabilityScopeFilter::External
            )
        })
        .filter(|sk| matches_skill_query(&query, &sk.name, &sk.description, &sk.source_label, ""))
        .collect();

    let selected_key = store.capabilities_ui.skills_selected_key.clone();
    let selected_entry = selected_key
        .as_deref()
        .and_then(|k| all_local.iter().find(|s| s.key == k))
        .or_else(|| filtered_local.first())
        .cloned();

    let total_all = total_local + total_gateway;
    let shown_all = filtered_local.len() + filtered_gateway.len();
    let live_err = store.live_integrations_error.clone();
    let gw_connected = store.http_client.gateway_config().is_some();

    let st_add = app_state.clone();
    let st_updates = app_state.clone();
    let st_rescan = app_state.clone();
    let st_scan = app_state.clone();
    let st_clear = app_state.clone();
    let search_clear_input = skills_search.cloned();

    let scope_tabs = {
        let st_scope = app_state.clone();
        let selected_idx = match scope_filter {
            CapabilityScopeFilter::All => 0,
            CapabilityScopeFilter::Global => 1,
            CapabilityScopeFilter::Project => 2,
            CapabilityScopeFilter::External => 3,
        };
        segmented_control(
            "set-skills-scope",
            vec![
                SegmentedOption {
                    id: "set-skills-scope-all".into(),
                    label: tr(locale, "All", "全部").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-skills-scope-global".into(),
                    label: tr(locale, "Global", "全局").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-skills-scope-project".into(),
                    label: tr(locale, "Project", "项目").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-skills-scope-external".into(),
                    label: tr(locale, "External", "外部").into(),
                    icon: None,
                },
            ],
            selected_idx,
            ControlSize::Compact,
            palette,
            move |idx, _, cx| {
                let next = match idx {
                    1 => CapabilityScopeFilter::Global,
                    2 => CapabilityScopeFilter::Project,
                    3 => CapabilityScopeFilter::External,
                    _ => CapabilityScopeFilter::All,
                };
                st_scope.update(cx, |s, cx| {
                    s.store.capabilities_ui.skills_scope_filter = next;
                    cx.notify();
                });
            },
        )
    };

    let master_pane = v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px(pad_x)
        .py_6()
        .overflow_y_scrollbar()
        .id("set-skills-master-scroll")
        .gap_4()
        // Header + Primary Add + Utility actions
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .flex_wrap()
                .child(flat_section_heading(
                    tr(locale, "Skills", "Skill"),
                    Some(tr(
                        locale,
                        "Local-first SKILL.md playbooks ($skill in Composer), imports, and external scans.",
                        "本地优先的 SKILL.md（输入框 $skill 调用）、多渠道导入与外部扫描。",
                    )),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            action_button(
                                "set-skills-add",
                                tr(locale, "+ Add Skill", "+ 添加 Skill"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_add.update(cx, |s, cx| {
                                    s.store.open_skill_add_modal(SkillAddTab::Local);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-skills-check-updates",
                                if checking_updates {
                                    tr(locale, "Checking…", "检查中…")
                                } else {
                                    tr(locale, "Check Updates", "检查更新")
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(checking_updates)
                            .on_click(move |_, _, cx| {
                                st_updates.update(cx, |s, cx| {
                                    s.check_all_skill_updates(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "int-local-skills-rescan",
                                tr(locale, "Re-scan Local", "重扫本地"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_rescan.update(cx, |s, cx| {
                                    s.store.refresh_local_skills();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-skills-scan",
                                tr(locale, "Scan Gateway", "扫描网关"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_scan.update(cx, |s, cx| {
                                    s.scan_gateway_capabilities(cx);
                                });
                            }),
                        ),
                ),
        )
        // Optional live gateway error banner
        .children(live_err.map(|err| {
            h_flex()
                .w_full()
                .min_w_0()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .rounded_lg()
                .bg(palette.danger.opacity(0.08))
                .border_1()
                .border_color(palette.danger.opacity(0.24))
                .child(
                    Icon::new(LucideIcon::TriangleAlert)
                        .size(palette.icon(13.5))
                        .text_color(palette.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.danger)
                        .child(err),
                )
        }))
        // Scope filter + Search row
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_wrap()
                .child(scope_tabs)
                .when_some(skills_search, |row, search_in| {
                    row.child(
                        h_flex()
                            .flex_1()
                            .min_w(px(140.0))
                            .max_w(px(300.0))
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("set-skills-search")
                                    .flex_1()
                                    .min_w(px(140.0))
                                    .max_w(px(260.0))
                                    .child(with_input_edit_context_menu(
                                        Input::new(search_in).small().cleanable(true),
                                        search_in,
                                        app_state,
                                    ))
                                    .test_support(),
                            )
                            .when(filtering, |r| {
                                r.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(format!("{shown_all} / {total_all}")),
                                )
                            }),
                    )
                }),
        )
        // Empty search-match state
        .when(filtering && shown_all == 0 && total_all > 0, |col| {
            col.child(
                v_flex()
                    .w_full()
                    .py_8()
                    .items_center()
                    .gap_2p5()
                    .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No skills match the current filter.",
                                "当前筛选条件下没有匹配的 Skill。",
                            )),
                    )
                    .child(
                        action_button(
                            "set-skills-clear-search",
                            tr(locale, "Clear search", "清除搜索"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, window, cx| {
                            if let Some(inp) = &search_clear_input {
                                inp.update(cx, |i, cx| i.set_value("", window, cx));
                            }
                            st_clear.update(cx, |s, cx| {
                                s.store.skills_search_query.clear();
                                s.store.capabilities_ui.skills_scope_filter =
                                    CapabilityScopeFilter::All;
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
        // Local & Managed Skill rows
        .when(!(filtering && shown_all == 0 && total_all > 0), |col| {
            let active_key = selected_entry.as_ref().map(|e| e.key.clone());
            col.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .pb_1()
                            .text_size(palette.fonts.sm)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(match locale {
                                Locale::ZhCn => {
                                    format!("本地与受管 Skill ({})", filtered_local.len())
                                }
                                Locale::EnUs => {
                                    format!("Local & Managed Skills ({})", filtered_local.len())
                                }
                            }),
                    )
                    .when(filtered_local.is_empty(), |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .py_4()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No skills in this filter. Click + Add Skill to import from folder, .zip, GitHub/URL, or create one.",
                                    "当前筛选下暂无 Skill。点击“+ 添加 Skill”可从本地目录、.zip、GitHub/URL 导入或新建。",
                                )),
                        )
                    })
                    .children({
                        let mut seen_slugs: HashSet<String> = HashSet::new();
                        let mut seen_names: HashSet<String> = HashSet::new();
                        filtered_local.into_iter().map(move |sk| {
                        let is_selected = active_key.as_deref() == Some(sk.key.as_str());
                        let has_update = matches!(
                            update_statuses.get(&sk.key),
                            Some(SkillUpdateStatus::UpdateAvailable { .. })
                        );
                        let row_key = sk.key.clone();
                        let row_id = if seen_slugs.insert(sk.slug.clone()) {
                            format!("set-skill-row-{}", sk.slug)
                        } else {
                            format!("set-skill-row-{}", sk.key)
                        };
                        let attach_id = if seen_names.insert(sk.name.clone()) {
                            format!("int-attach-sk-{}", sk.name)
                        } else {
                            format!("int-attach-sk-{}", sk.key)
                        };
                        let sk_name = sk.name.clone();
                        let sk_name_toggle = sk.name.clone();
                        let sk_path = sk.path.display().to_string();
                        let managed_scope = sk.scope;
                        let st_select = app_state.clone();
                        let st_toggle = app_state.clone();
                        let st_attach = app_state.clone();
                        let row_bg = if is_selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::Hsla::transparent_black()
                        };

                        h_flex()
                            .id(ElementId::Name(row_id.into()))
                            .w_full()
                            .min_w_0()
                            .px_2p5()
                            .py_2()
                            .gap_2p5()
                            .rounded_md()
                            .bg(row_bg)
                            .when(!is_selected, |row| row.hover(|s| s.bg(palette.bg_row_hover)))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .on_click(move |_, _, cx| {
                                let k = row_key.clone();
                                st_select.update(cx, |s, cx| {
                                    s.store.capabilities_ui.skills_selected_key = Some(k);
                                    s.store.capabilities_ui.skills_editing = false;
                                    s.store.capabilities_ui.confirm_delete_skill = None;
                                    cx.notify();
                                });
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if sk.enabled {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .child(format!("${}", sk.name)),
                                            )
                                            .child({
                                                let already_mentions_ro = sk
                                                    .source_label
                                                    .contains("只读")
                                                    || sk
                                                        .source_label
                                                        .to_ascii_lowercase()
                                                        .contains("read-only");
                                                let badge_text = if sk.read_only
                                                    && !already_mentions_ro
                                                {
                                                    match locale {
                                                        Locale::ZhCn => {
                                                            format!("{} · 只读", sk.source_label)
                                                        }
                                                        Locale::EnUs => format!(
                                                            "{} · Read-only",
                                                            sk.source_label
                                                        ),
                                                    }
                                                } else {
                                                    sk.source_label.clone()
                                                };
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.bg_surface)
                                                    .border_1()
                                                    .border_color(palette.border_subtle)
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(badge_text)
                                            })
                                            .when(has_update, |r| {
                                                r.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.accent.opacity(0.14))
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.accent)
                                                        .child(tr(locale, "Update", "有更新")),
                                                )
                                            })
                                            .when_some(sk.shadowed_by.clone(), |r, by| {
                                                r.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.warning)
                                                        .child(match locale {
                                                            Locale::ZhCn => format!("被 {by} 覆盖"),
                                                            Locale::EnUs => format!("shadowed by {by}"),
                                                        }),
                                                )
                                            }),
                                    )
                                    .when(!sk.description.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(sk.description.clone()),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("set-skill-actions-{}", sk.key).into(),
                                    ))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(match managed_scope {
                                        Some(scope) => Switch::new(ElementId::Name(
                                            format!("set-skill-toggle-{}", sk.key).into(),
                                        ))
                                        .checked(sk.enabled)
                                        .small()
                                        .on_click(move |checked, _, cx| {
                                            let n = sk_name_toggle.clone();
                                            st_toggle.update(cx, |s, cx| {
                                                s.toggle_skill_enabled(n, scope, *checked, cx);
                                            });
                                        })
                                        .into_any_element(),
                                        None => div()
                                            .id(ElementId::Name(
                                                format!("set-skill-ro-{}", sk.key).into(),
                                            ))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(tr(
                                                    locale,
                                                    "Read-only external skill — copy into QioQio to toggle or edit.",
                                                    "只读外部 Skill — 复制到 QioQio 后可独立开关或编辑。",
                                                ))
                                                .build(window, cx)
                                            })
                                            .child(
                                                Switch::new(ElementId::Name(
                                                    format!("set-skill-toggle-{}", sk.key).into(),
                                                ))
                                                .checked(sk.enabled)
                                                .disabled(true)
                                                .small(),
                                            )
                                            .into_any_element(),
                                    })
                                    .child(
                                        action_button(
                                            ElementId::Name(attach_id.into()),
                                            tr(locale, "Use", "引用"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let name = sk_name.clone();
                                            let path = sk_path.clone();
                                            st_attach.update(cx, |s, cx| {
                                                s.store.add_composer_chip(
                                                    ContextChipKind::Skill,
                                                    &format!("${name}"),
                                                    &path,
                                                );
                                                s.store.primary_mode = PrimaryMode::Workspace;
                                                cx.notify();
                                            });
                                        }),
                                    ),
                            )
                            .test_support()
                        })
                    }),
            )
            // Gateway-discovered skills section (preserving `set-gw-skill-<id>`)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .pt_2()
                    .gap_1()
                    .child(
                        div()
                            .pb_1()
                            .text_size(palette.fonts.sm)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(match locale {
                                Locale::ZhCn => {
                                    format!("网关发现的 Skill ({})", filtered_gateway.len())
                                }
                                Locale::EnUs => {
                                    format!("Gateway Discovered Skills ({})", filtered_gateway.len())
                                }
                            }),
                    )
                    .when(total_gateway == 0, |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .py_2()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(if gw_connected {
                                    tr(
                                        locale,
                                        "No Gateway-indexed skills yet. Click Scan Gateway to refresh.",
                                        "暂未索引到网关 Skill，请点击“扫描网关”刷新。",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Gateway qioqiod is offline. Local skills above work fully offline.",
                                        "网关 qioqiod 未连接。上方本地与受管 Skill 可离线独立使用。",
                                    )
                                }),
                        )
                    })
                    .children(filtered_gateway.into_iter().map(|sk| {
                        v_flex()
                            .id(ElementId::Name(format!("set-gw-skill-{}", sk.id).into()))
                            .w_full()
                            .min_w_0()
                            .py_2()
                            .gap_0p5()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .justify_between()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(sk.name),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(sk.source_label),
                                    ),
                            )
                            .when(!sk.description.is_empty(), |c| {
                                c.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(sk.description),
                                )
                            })
                            .test_support()
                    })),
            )
        });

    let hide_empty_inspector = narrow_hide_empty && selected_entry.is_none();
    let inspector_pane = (!hide_empty_inspector).then(|| {
        inspector::render_skill_inspector(
            app_state,
            selected_entry.as_ref(),
            inspector_w,
            palette,
            window,
            cx,
        )
    });

    h_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .child(master_pane)
        .when_some(inspector_pane, gpui_kit::ParentElement::child)
        .into_any_element()
}
