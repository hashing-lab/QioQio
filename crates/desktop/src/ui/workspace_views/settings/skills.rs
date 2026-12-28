use super::super::*;

fn matches_skill_query(query: &str, name: &str, desc: &str, source: &str, extra: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    name.to_ascii_lowercase().contains(query)
        || desc.to_ascii_lowercase().contains(query)
        || source.to_ascii_lowercase().contains(query)
        || extra.to_ascii_lowercase().contains(query)
}

fn format_section_count(
    locale: Locale,
    zh_label: &str,
    en_label: &str,
    shown: usize,
    total: usize,
    filtering: bool,
) -> String {
    let label = match locale {
        Locale::ZhCn => zh_label,
        Locale::EnUs => en_label,
    };
    if filtering && shown != total {
        format!("{label} ({shown} / {total})")
    } else {
        format!("{label} ({total})")
    }
}

/// Standalone `Settings → Skill` page showing local `SKILL.md` playbooks and all
/// Gateway-discovered skills without truncation, with in-page search and `$skill` attachment.
pub(super) fn render_settings_skills_tab(
    app_state: &Entity<AppState>,
    skills_search: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;

    let query_raw = store.skills_search_query.trim().to_owned();
    let query = query_raw.to_ascii_lowercase();
    let filtering = !query.is_empty();

    let all_local = store.local_skills.clone();
    let total_local = all_local.len();
    let filtered_local: Vec<_> = all_local
        .into_iter()
        .filter(|sk| {
            let path = sk.path.display().to_string();
            matches_skill_query(&query, &sk.name, &sk.description, &sk.source_label, &path)
        })
        .collect();

    let all_gateway = store
        .live_capabilities
        .as_ref()
        .map(|c| c.skills.clone())
        .unwrap_or_default();
    let total_gateway = all_gateway.len();
    let filtered_gateway: Vec<_> = all_gateway
        .into_iter()
        .filter(|sk| matches_skill_query(&query, &sk.name, &sk.description, &sk.source_label, ""))
        .collect();

    let total_all = total_local + total_gateway;
    let shown_all = filtered_local.len() + filtered_gateway.len();
    let live_err = store.live_integrations_error.clone();
    let gw_connected = store.http_client.gateway_config().is_some();

    let st_rescan_local = app_state.clone();
    let st_scan = app_state.clone();
    let st_clear = app_state.clone();
    let search_clear_input = skills_search.cloned();

    v_flex()
        .w_full()
        .min_w_0()
        .gap_5()
        // Header + Rescan / Scan Gateway actions
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .child(flat_section_heading(
                    tr(locale, "Skills", "Skill"),
                    Some(tr(
                        locale,
                        "Local SKILL.md playbooks ($skill in Composer) and Gateway-discovered skills.",
                        "本地工作区与网关发现的 SKILL.md（在输入框中使用 $skill 调用）。",
                    )),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_2()
                        .child(
                            action_button(
                                "int-local-skills-rescan",
                                tr(locale, "Re-scan Local", "重扫本地目录"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_rescan_local.update(cx, |s, cx| {
                                    s.store.refresh_local_skills();
                                    let n = s.store.local_skills.len();
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        match locale {
                                            Locale::ZhCn => format!("已发现 {n} 个本地 Skill"),
                                            Locale::EnUs => format!("Found {n} local skill(s)"),
                                        },
                                        None,
                                    );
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
        // In-page search bar
        .when_some(skills_search, |col, search_in| {
            col.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .id("set-skills-search")
                            .flex_1()
                            .max_w(px(360.0))
                            .min_w_0()
                            .child(with_input_edit_context_menu(
                                Input::new(search_in).small().cleanable(true),
                                search_in,
                                app_state,
                            ))
                            .test_support(),
                    )
                    .when(filtering, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::ZhCn => {
                                        format!("匹配 {shown_all} / {total_all} 项")
                                    }
                                    Locale::EnUs => {
                                        format!("Showing {shown_all} of {total_all}")
                                    }
                                }),
                        )
                    }),
            )
        })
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
                                "No skills match the current search.",
                                "当前搜索条件下没有匹配的 Skill。",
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
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
        // Local & Gateway Skill sections
        .when(!(filtering && shown_all == 0 && total_all > 0), |col| {
            col.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .pb_1()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(format_section_count(
                                locale,
                                "本地工作区 Skill",
                                "Local Workspace Skills",
                                filtered_local.len(),
                                total_local,
                                filtering,
                            )),
                    )
                    .when(total_local == 0, |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No local SKILL.md files detected under workspace `skills/`, `.qioqio/skills/`, or `$QIOQIO_HOME/skills/`.",
                                    "在工作区 `skills/`、`.qioqio/skills/` 或 `$QIOQIO_HOME/skills/` 下未检测到 SKILL.md 文件。",
                                )),
                        )
                    })
                    .when(total_local > 0 && filtered_local.is_empty(), |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No local skills match the current search.",
                                    "没有匹配的本地工作区 Skill。",
                                )),
                        )
                    })
                    .children(filtered_local.into_iter().map(|sk| {
                        let sk_name = sk.name.clone();
                        let sk_path = sk.path.display().to_string();
                        let sk_path_display = sk_path.clone();
                        let st_attach = app_state.clone();
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .py_2p5()
                            .gap_3()
                            .justify_between()
                            .items_center()
                            .border_t_1()
                            .border_color(palette.border_subtle)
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
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(format!("${}", sk.name)),
                                            )
                                            .child(
                                                div()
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
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(sk_path_display),
                                    ),
                            )
                            .child(
                                action_button(
                                    ElementId::Name(format!("int-attach-sk-{}", sk.name).into()),
                                    tr(locale, "Attach $skill", "附加 $skill"),
                                    ControlTone::Secondary,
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
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            match locale {
                                                Locale::ZhCn => format!("已附加 ${name}"),
                                                Locale::EnUs => format!("Attached ${name}"),
                                            },
                                            Some(path),
                                        );
                                        cx.notify();
                                    });
                                }),
                            )
                    })),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .pb_1()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(format_section_count(
                                locale,
                                "网关发现的 Skill",
                                "Gateway Discovered Skills",
                                filtered_gateway.len(),
                                total_gateway,
                                filtering,
                            )),
                    )
                    .when(total_gateway == 0, |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .py_3()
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
                                        "No Gateway-indexed skills yet. Click Scan Gateway when qioqiod is running.",
                                        "暂未索引到网关 Skill，请在 qioqiod 运行后点击“扫描网关”。",
                                    )
                                }),
                        )
                    })
                    .when(total_gateway > 0 && filtered_gateway.is_empty(), |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No Gateway-discovered skills match the current search.",
                                    "没有匹配的网关发现 Skill。",
                                )),
                        )
                    })
                    .children(filtered_gateway.into_iter().map(|sk| {
                        v_flex()
                            .id(ElementId::Name(format!("set-gw-skill-{}", sk.id).into()))
                            .w_full()
                            .min_w_0()
                            .py_2p5()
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
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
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
        })
        .into_any_element()
}
