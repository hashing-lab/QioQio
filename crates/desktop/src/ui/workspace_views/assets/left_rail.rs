//! Collapsible internal left navigation & facet rail (`~208px`) inside `PrimaryMode::Assets`.
//!
//! Houses 3-layer + `All` scope switcher with live counts, Kind filters + dynamic `Entity`
//! subtype grouping (`attrs_json["type"]`), sensitivity/archive quick filters, clickable `#tag`
//! counts, and the pinned bottom `M16` (`m16_asset_space`) Agent linkage status & toggle card.

use gpui_kit::{FontWeight, Hsla};
use qioqio_assets::{AssetKind, AssetScope};

use super::super::*;
use super::{kind_icon, kind_label, scope_label};
use crate::state::AssetScopeFilter;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

fn rail_section_heading(label: &str, pal: &DesktopPalette) -> AnyElement {
    div()
        .px_2()
        .pt_1p5()
        .pb_0p5()
        .text_size(pal.fonts.micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_muted)
        .child(label.to_owned())
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn rail_nav_row(
    id: impl Into<ElementId>,
    icon: Option<LucideIcon>,
    label: String,
    count: Option<usize>,
    active: bool,
    indented: bool,
    accent_dot: Option<Hsla>,
    pal: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let p = *pal;
    let row_bg = if active {
        p.bg_row_active
    } else {
        gpui_kit::transparent_black()
    };
    let fg = if active {
        p.text_primary
    } else {
        p.text_secondary
    };
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .min_h(px(28.0))
        .when(indented, |r| r.pl_5().pr_2())
        .when(!indented, gpui_kit::Styled::px_2)
        .py_1()
        .gap_1p5()
        .items_center()
        .justify_between()
        .rounded_md()
        .cursor_pointer()
        .bg(row_bg)
        .hover(move |s| s.bg(if active { p.bg_row_active } else { p.bg_row_hover }))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .when_some(accent_dot, |row, col| {
                    row.child(div().size(px(6.0)).flex_shrink_0().rounded_full().bg(col))
                })
                .when_some(icon, |row, ic| {
                    row.child(
                        Icon::new(ic)
                            .size(p.icon(13.0))
                            .text_color(if active { p.accent } else { p.text_muted }),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(p.fonts.xs)
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(fg)
                        .child(label),
                ),
        )
        .when_some(count, |row, n| {
            row.child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .bg(if active {
                        p.accent.opacity(0.14)
                    } else {
                        p.bg_canvas
                    })
                    .font_family(p.mono_font_family)
                    .text_size(p.fonts.micro)
                    .text_color(if active { p.accent } else { p.text_muted })
                    .child(n.to_string()),
            )
        })
        .test_support()
        .into_any_element()
}

pub(super) fn render_assets_left_rail(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let a = &store.assets;

    let scope_filter = a.scope_filter;
    let counts = a.scope_counts;
    let kind_filter = a.kind_filter;
    let subtype_filter = a.entity_subtype_filter.clone();
    let tag_filter = a.tag_filter.clone();
    let only_secret = a.only_secret;
    let include_archived = a.include_archived;
    let kind_counts = a.kind_counts.clone();
    let mut subtypes: Vec<(String, usize)> = a
        .entity_subtype_counts
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    subtypes.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));

    let mut tags: Vec<(String, usize)> = a
        .tag_counts
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    tags.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));

    let active_project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "No active project", "未选择项目").to_owned());
    let active_thread_title = store
        .active_thread()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tr(locale, "No active session", "无活动会话").to_owned());

    let active_concrete_dir = match scope_filter {
        AssetScopeFilter::Scoped(sc) => store.resolved_asset_dir(sc),
        AssetScopeFilter::All => store.resolved_asset_dir(store.default_write_asset_scope()),
    };

    let m16 = store.m16_asset_space_status();
    let st_open_dir = app_state.clone();
    let st_m16_toggle = app_state.clone();
    let st_m16_writes = app_state.clone();
    let st_m16_settings = app_state.clone();
    let st_secret = app_state.clone();
    let st_arch = app_state.clone();

    let scope_items: [(AssetScopeFilter, &'static str, LucideIcon, String, usize); 4] = [
        (
            AssetScopeFilter::All,
            "assets-scope-all",
            LucideIcon::Layers,
            tr(locale, "All Scopes", "全部").to_owned(),
            counts.all,
        ),
        (
            AssetScopeFilter::Scoped(AssetScope::Global),
            "assets-scope-global",
            LucideIcon::Globe,
            scope_label(AssetScope::Global, locale).to_owned(),
            counts.global,
        ),
        (
            AssetScopeFilter::Scoped(AssetScope::Project),
            "assets-scope-project",
            LucideIcon::Folder,
            scope_label(AssetScope::Project, locale).to_owned(),
            counts.project,
        ),
        (
            AssetScopeFilter::Scoped(AssetScope::Session),
            "assets-scope-session",
            LucideIcon::MessageSquare,
            scope_label(AssetScope::Session, locale).to_owned(),
            counts.session,
        ),
    ];

    let kind_items: [(Option<AssetKind>, &'static str, Option<LucideIcon>, &'static str); 7] = [
        (None, "assets-kind-all", None, tr(locale, "All Types", "全部类型")),
        (Some(AssetKind::Entity), "assets-kind-entity", Some(kind_icon(AssetKind::Entity)), kind_label(AssetKind::Entity, locale)),
        (Some(AssetKind::Image), "assets-kind-image", Some(kind_icon(AssetKind::Image)), kind_label(AssetKind::Image, locale)),
        (Some(AssetKind::Document), "assets-kind-document", Some(kind_icon(AssetKind::Document)), kind_label(AssetKind::Document, locale)),
        (Some(AssetKind::Snippet), "assets-kind-snippet", Some(kind_icon(AssetKind::Snippet)), kind_label(AssetKind::Snippet, locale)),
        (Some(AssetKind::Note), "assets-kind-note", Some(kind_icon(AssetKind::Note)), kind_label(AssetKind::Note, locale)),
        (Some(AssetKind::File), "assets-kind-file", Some(kind_icon(AssetKind::File)), kind_label(AssetKind::File, locale)),
    ];

    let scope_total_kinds: usize = kind_counts.values().sum();

    v_flex()
        .id("assets-left-rail")
        .w(px(212.0))
        .flex_shrink_0()
        .h_full()
        .min_h_0()
        .bg(pal.bg_sidebar)
        .border_r_1()
        .border_color(pal.border_subtle)
        // Scrollable top/middle facets
        .child(
            div()
                .id("assets-left-rail-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px_2()
                .py_2()
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        // 1. Scopes
                        .child(rail_section_heading(
                            tr(locale, "Scopes", "作用域"),
                            &pal,
                        ))
                        .children(scope_items.into_iter().map(|(filt, id, ic, label, n)| {
                            let st = app_state.clone();
                            let active = scope_filter == filt;
                            rail_nav_row(
                                id,
                                Some(ic),
                                label,
                                Some(n),
                                active,
                                false,
                                None,
                                &pal,
                                move |_, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.set_assets_scope_filter(filt);
                                        cx.notify();
                                    });
                                },
                            )
                        }))
                        // Context subtitle + Open dir
                        .child(
                            h_flex()
                                .w_full()
                                .px_2()
                                .py_1()
                                .gap_1()
                                .items_center()
                                .justify_between()
                                .rounded_md()
                                .bg(pal.bg_canvas.opacity(0.6))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(format!(
                                                    "{}: {active_project_name}",
                                                    tr(locale, "Project", "项目")
                                                )),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(format!(
                                                    "{}: {active_thread_title}",
                                                    tr(locale, "Session", "会话")
                                                )),
                                        ),
                                )
                                .when_some(active_concrete_dir, |row, dir| {
                                    row.child(
                                        icon_button(
                                            "assets-rail-open-dir",
                                            LucideIcon::FolderOpen,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(format!(
                                            "{} · {}",
                                            tr(locale, "Open asset directory", "打开资产库目录"),
                                            dir.display()
                                        ))
                                        .on_click(move |_, _, cx| {
                                            let p = dir.clone();
                                            st_open_dir.update(cx, |s, cx| {
                                                let _ = std::fs::create_dir_all(&p);
                                                s.store.reveal_asset_in_folder(&p);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                        )
                        // 2. Kinds + dynamic Entity subtypes
                        .child(rail_section_heading(
                            tr(locale, "Types", "类型"),
                            &pal,
                        ))
                        .children(kind_items.into_iter().flat_map(|(k_opt, id, ic, label)| {
                            let mut rows = Vec::new();
                            let st = app_state.clone();
                            let active = kind_filter == k_opt && subtype_filter.is_none();
                            let cnt = match k_opt {
                                None => Some(scope_total_kinds),
                                Some(k) => kind_counts.get(&k).copied().filter(|&c| c > 0),
                            };
                            rows.push(rail_nav_row(
                                id,
                                ic,
                                label.to_owned(),
                                cnt,
                                active,
                                false,
                                None,
                                &pal,
                                move |_, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.set_assets_entity_subtype_filter(None);
                                        s.store.set_assets_kind_filter(k_opt);
                                        cx.notify();
                                    });
                                },
                            ));
                            if k_opt == Some(AssetKind::Entity) && !subtypes.is_empty() {
                                for (sub, sub_cnt) in subtypes.iter().take(12) {
                                    let sub_active = subtype_filter
                                        .as_deref()
                                        .is_some_and(|cur| cur.eq_ignore_ascii_case(sub));
                                    let sub_val = sub.clone();
                                    let st_sub = app_state.clone();
                                    rows.push(rail_nav_row(
                                        ElementId::Name(format!("assets-subtype-{sub}").into()),
                                        None,
                                        sub.clone(),
                                        Some(*sub_cnt),
                                        sub_active,
                                        true,
                                        Some(if sub_active { pal.accent } else { pal.text_muted.opacity(0.6) }),
                                        &pal,
                                        move |_, cx| {
                                            let next = (!sub_active).then(|| sub_val.clone());
                                            st_sub.update(cx, |s, cx| {
                                                s.store.set_assets_entity_subtype_filter(next);
                                                cx.notify();
                                            });
                                        },
                                    ));
                                }
                            }
                            rows
                        }))
                        // 3. Quick filters
                        .child(rail_section_heading(
                            tr(locale, "Quick Filters", "快捷筛选"),
                            &pal,
                        ))
                        .child(rail_nav_row(
                            "assets-filter-secret",
                            Some(LucideIcon::Lock),
                            tr(locale, "Secret only", "仅看机密").to_owned(),
                            None,
                            only_secret,
                            false,
                            None,
                            &pal,
                            move |_, cx| {
                                st_secret.update(cx, |s, cx| {
                                    s.store.set_assets_only_secret(!only_secret);
                                    cx.notify();
                                });
                            },
                        ))
                        .child(rail_nav_row(
                            "assets-filter-archived",
                            Some(LucideIcon::Archive),
                            tr(locale, "Include archived", "显示已归档").to_owned(),
                            None,
                            include_archived,
                            false,
                            None,
                            &pal,
                            move |_, cx| {
                                st_arch.update(cx, |s, cx| {
                                    s.store.set_assets_include_archived(!include_archived);
                                    cx.notify();
                                });
                            },
                        ))
                        // 4. Tags
                        .when(!tags.is_empty(), |col| {
                            col.child(rail_section_heading(tr(locale, "Tags", "标签"), &pal))
                                .children(tags.into_iter().take(18).map(|(tag, cnt)| {
                                    let active = tag_filter
                                        .as_deref()
                                        .is_some_and(|t| t.eq_ignore_ascii_case(&tag));
                                    let tag_click = tag.clone();
                                    let st_t = app_state.clone();
                                    rail_nav_row(
                                        ElementId::Name(format!("assets-tag-{tag}").into()),
                                        None,
                                        format!("#{tag}"),
                                        Some(cnt),
                                        active,
                                        false,
                                        None,
                                        &pal,
                                        move |_, cx| {
                                            let next = (!active).then(|| tag_click.clone());
                                            st_t.update(cx, |s, cx| {
                                                s.store.set_assets_tag_filter(next);
                                                cx.notify();
                                            });
                                        },
                                    )
                                }))
                        }),
                ),
        )
        // 5. Pinned bottom M16 Agent Linkage Status Card
        .child(
            v_flex()
                .id("assets-m16-card")
                .w_full()
                .p_2p5()
                .gap_1p5()
                .border_t_1()
                .border_color(pal.border_subtle)
                .bg(pal.bg_surface)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .size(px(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(if m16.enabled {
                                            pal.success
                                        } else {
                                            pal.text_muted.opacity(0.45)
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(tr(locale, "M16 Agent Sync", "M16 Agent 联动")),
                                ),
                        )
                        .child(
                            action_button(
                                "assets-m16-toggle",
                                if m16.enabled {
                                    tr(locale, "On", "已开")
                                } else {
                                    tr(locale, "Off", "开启")
                                },
                                if m16.enabled {
                                    ControlTone::Primary
                                } else {
                                    ControlTone::Secondary
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(
                                locale,
                                "Toggle M16 Asset Space tools for the Agent (applies on next turn)",
                                "一键开/关 Agent 侧 M16 资产空间工具（下一轮对话生效）",
                            ))
                            .on_click(move |_, _, cx| {
                                st_m16_toggle.update(cx, |s, cx| {
                                    s.store.toggle_m16_asset_space();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(if m16.enabled {
                            match locale {
                                Locale::ZhCn => format!(
                                    "{} · {}",
                                    m16.scope_label(locale),
                                    if m16.allow_agent_writes {
                                        "允许 Agent 读写"
                                    } else {
                                        "仅只读检索"
                                    }
                                ),
                                Locale::EnUs => format!(
                                    "{} · {}",
                                    m16.scope_label(locale),
                                    if m16.allow_agent_writes {
                                        "Read & Write"
                                    } else {
                                        "Read-Only"
                                    }
                                ),
                            }
                        } else {
                            tr(
                                locale,
                                "Off by default to keep prompt cache lean.",
                                "默认关闭以节省上下文；开启后 Agent 可读写资产。",
                            )
                            .to_owned()
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .when(m16.enabled, |row| {
                            row.child(
                                action_button(
                                    "assets-m16-writes-toggle",
                                    if m16.allow_agent_writes {
                                        tr(locale, "Read/Write", "可读写")
                                    } else {
                                        tr(locale, "Read-Only", "只读")
                                    },
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_m16_writes.update(cx, |s, cx| {
                                        s.store.toggle_m16_agent_writes();
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "assets-m16-settings-btn",
                                tr(locale, "Configure", "模块设置"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Settings))
                            .on_click(move |_, _, cx| {
                                st_m16_settings.update(cx, |s, cx| {
                                    s.store.open_m16_module_settings(0.0);
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .test_support(),
        )
        .test_support()
        .into_any_element()
}
