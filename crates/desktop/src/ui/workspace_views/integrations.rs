use super::*;

/// Primary `Integrations` surface (External Agents / Skills & MCP / Browser Extension / Endpoints & Bypass).
pub fn render_integrations_view(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    render_integrations_view_with_inputs(app_state, None, palette, cx)
}

/// Primary `Integrations` surface with optional form inputs for Web Research endpoints.
pub fn render_integrations_view_with_inputs(
    app_state: &Entity<AppState>,
    inputs: Option<&WorkspaceViewInputs<'_>>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.integrations_tab;
    let caps = store.live_capabilities.clone();
    let pairs = store.live_extension_pairs.clone();
    let endpoints = store.live_endpoints.clone();
    let bypass = store.live_bypass.clone();
    let live_err = store.live_integrations_error.clone();

    let st_nav = app_state.clone();
    let st_refresh = app_state.clone();
    let st_scan = app_state.clone();

    let int_locale = store.active_locale();
    let subnav_items: Vec<(IntegrationsTab, &'static str)> = IntegrationsTab::ALL
        .into_iter()
        .map(|tab| (tab, tab.label_for(int_locale)))
        .collect();

    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px_10()
        .py_8()
        .overflow_y_scrollbar()
        .id("integrations-main-scroll")
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .max_w(px(940.0))
                .mx_auto()
                .pb_16()
                .gap_6()
                .child(render_page_subtabs(
                    t(int_locale, UiText::ModeIntegrations),
                    &subnav_items,
                    active_tab,
                    palette,
                    move |tab, cx| {
                        st_nav.update(cx, |s, cx| {
                            s.store.integrations_tab = tab;
                            if s.store.http_client.gateway_config().is_some() {
                                s.refresh_gateway_integrations(cx);
                            }
                            cx.notify();
                        });
                    },
                ))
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
                .child(match active_tab {
                            IntegrationsTab::Agents => {
                                render_integrations_agents_tab(app_state, palette, cx)
                            }
                            IntegrationsTab::Capabilities => {
                                let local_skills = store.local_skills.clone();
                                let skills = caps.as_ref().map(|c| c.skills.clone()).unwrap_or_default();
                                let mcps = caps.as_ref().map(|c| c.mcp_servers.clone()).unwrap_or_default();
                                let st_rescan_local = app_state.clone();
                                v_flex()
                                    .gap_5()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(flat_section_heading(
                                                tr(int_locale, "Skills & MCP", "技能与 MCP"),
                                                Some(tr(
                                                    int_locale,
                                                    "Local SKILL.md skills ($skill in Composer) and MCP servers governed by qioqiod.",
                                                    "由 qioqiod 管理的本地 SKILL.md 技能（输入 `$skill` 调用）与 MCP 服务器。",
                                                )),
                                                palette,
                                            ))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "int-local-skills-rescan",
                                                            tr(
                                                                int_locale,
                                                                "Re-scan Local",
                                                                "重扫本地目录",
                                                            ),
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
                                                                    match int_locale {
                                                                        Locale::ZhCn => format!(
                                                                            "已发现 {n} 个本地技能"
                                                                        ),
                                                                        Locale::EnUs => format!(
                                                                            "Found {n} local skill(s)"
                                                                        ),
                                                                    },
                                                                    None,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "int-caps-scan",
                                                            tr(
                                                                int_locale,
                                                                "Scan Gateway",
                                                                "扫描网关能力",
                                                            ),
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
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "本地工作区技能 ({})",
                                                            local_skills.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Local Workspace Skills ({})",
                                                            local_skills.len()
                                                        ),
                                                    }),
                                            )
                                            .when(local_skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No local SKILL.md files detected under workspace `skills/`, `.qioqio/skills/`, or `$QIOQIO_HOME/skills/`.",
                                                            "在工作区 `skills/`、`.qioqio/skills/` 或 `$QIOQIO_HOME/skills/` 下未检测到 SKILL.md 文件。",
                                                        )),
                                                )
                                            })
                                            .children(local_skills.into_iter().take(20).map(|sk| {
                                                let sk_name = sk.name.clone();
                                                let sk_path = sk.path.display().to_string();
                                                let sk_path_display = sk_path.clone();
                                                let st_attach = app_state.clone();
                                                h_flex()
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
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(13.0))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(format!("${}", sk.name)),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(11.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(sk.source_label),
                                                                    ),
                                                            )
                                                            .when(!sk.description.is_empty(), |c| {
                                                                c.child(
                                                                    div()
                                                                        .text_size(palette.fs(12.0))
                                                                        .text_color(palette.text_secondary)
                                                                        .truncate()
                                                                        .child(sk.description),
                                                                )
                                                            })
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(11.0))
                                                                    .text_color(palette.text_muted)
                                                                    .truncate()
                                                                    .child(sk_path_display),
                                                            ),
                                                    )
                                                    .child(
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("int-attach-sk-{}", sk.name).into(),
                                                            ),
                                                            tr(
                                                                int_locale,
                                                                "Attach $skill",
                                                                "附加 $skill",
                                                            ),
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
                                                                    match int_locale {
                                                                        Locale::ZhCn => {
                                                                            format!("已附加 ${name}")
                                                                        }
                                                                        Locale::EnUs => format!(
                                                                            "Attached ${name}"
                                                                        ),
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
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "网关发现的技能 ({})",
                                                            skills.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Gateway Discovered Skills ({})",
                                                            skills.len()
                                                        ),
                                                    }),
                                            )
                                            .when(skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No Gateway-indexed skills yet. Click Scan Gateway when qioqiod is running.",
                                                            "暂未索引到网关技能，请在 qioqiod 运行后点击“扫描网关能力”。",
                                                        )),
                                                )
                                            })
                                            .children(skills.into_iter().take(20).map(|sk| {
                                                v_flex()
                                                    .py_2p5()
                                                    .gap_0p5()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(13.0))
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(sk.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(sk.source_label),
                                                            ),
                                                    )
                                                    .when(!sk.description.is_empty(), |c| {
                                                        c.child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_secondary)
                                                                .child(sk.description),
                                                        )
                                                    })
                                            })),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(match int_locale {
                                                        Locale::ZhCn => {
                                                            format!("MCP 服务器 ({})", mcps.len())
                                                        }
                                                        Locale::EnUs => {
                                                            format!("MCP Servers ({})", mcps.len())
                                                        }
                                                    }),
                                            )
                                            .when(mcps.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No MCP servers detected.",
                                                            "未检测到 MCP 服务器。",
                                                        )),
                                                )
                                            })
                                            .children(mcps.into_iter().map(|srv| {
                                                h_flex()
                                                    .py_2p5()
                                                    .justify_between()
                                                    .items_center()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        v_flex()
                                                            .gap_0p5()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(13.0))
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(srv.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(12.0))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!(
                                                                        "{} · {}",
                                                                        srv.transport, srv.command_or_url
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_secondary)
                                                            .child(srv.connection_status),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                            IntegrationsTab::Browser => {
                                let gw_endpoint_label = store
                                    .http_client
                                    .gateway_config()
                                    .map(|ep| match int_locale {
                                        Locale::ZhCn => {
                                            format!("已连接 {} · 等待配对", ep.base_url)
                                        }
                                        Locale::EnUs => {
                                            format!("Connected to {} · Ready for pairing", ep.base_url)
                                        }
                                    });
                                let st_ext_start = app_state.clone();
                                v_flex()
                                .gap_4()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(flat_section_heading(
                                            tr(int_locale, "Browser Extension", "浏览器扩展"),
                                            Some(tr(
                                                int_locale,
                                                "MV3 web AI bridge with explicit user pairing and opt-in workspace disclosure.",
                                                "支持显式用户配对与按需工作区授权的 MV3 网页 AI 桥接扩展。",
                                            )),
                                            palette,
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .when(gw_endpoint_label.is_none(), |row| {
                                                    row.child(
                                                        action_button(
                                                            "int-ext-start-gw",
                                                            tr(
                                                                int_locale,
                                                                "Start qioqiod",
                                                                "启动 qioqiod",
                                                            ),
                                                            ControlTone::Primary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_ext_start.update(cx, |s, cx| {
                                                                s.start_or_connect_qioqiod(cx);
                                                            });
                                                        }),
                                                    )
                                                })
                                                .child(
                                                    action_button(
                                                        "int-ext-refresh",
                                                        tr(int_locale, "Refresh", "刷新"),
                                                        ControlTone::Secondary,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                            st_refresh.update(cx, |s, cx| {
                                                                s.refresh_gateway_integrations(cx);
                                                            });
                                                        }),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(12.0))
                                        .text_color(if gw_endpoint_label.is_some() {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(gw_endpoint_label.unwrap_or_else(|| {
                                            tr(
                                                int_locale,
                                                "qioqiod is not connected. Start qioqiod before pairing the Chrome extension.",
                                                "qioqiod 尚未连接，请先启动 qioqiod 再配对 Chrome 扩展。",
                                            )
                                            .to_owned()
                                        })),
                                )
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .when(pairs.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .py_6()
                                                    .text_size(palette.fs(13.0))
                                                    .text_color(palette.text_muted)
                                                    .child(tr(
                                                        int_locale,
                                                        "No pending browser extension pairing requests. Start pairing from the QioQio Chrome extension to approve here.",
                                                        "暂无待审批的浏览器扩展配对请求。在 QioQio Chrome 扩展中发起配对后可在此批准。",
                                                    )),
                                            )
                                        })
                                        .children(pairs.into_iter().map(|sess| {
                                            let pid_ok = sess.pair_id.clone();
                                            let pid_no = sess.pair_id.clone();
                                            let st_ok = app_state.clone();
                                            let st_no = app_state.clone();
                                            h_flex()
                                                .py_3()
                                                .justify_between()
                                                .items_center()
                                                .border_b_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    v_flex()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(
                                                                    sess.extension_name
                                                                        .unwrap_or_else(|| sess.extension_id.clone()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(sess.extension_origin),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!("ext-ok-{}", sess.pair_id).into(),
                                                                ),
                                                                tr(
                                                                    int_locale,
                                                                    "Approve",
                                                                    "批准",
                                                                ),
                                                                ControlTone::Primary,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let id = pid_ok.clone();
                                                                st_ok.update(cx, |s, cx| {
                                                                    s.decide_extension_pair(id, true, cx);
                                                                });
                                                            }),
                                                        )
                                                        .child(
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!("ext-no-{}", sess.pair_id).into(),
                                                                ),
                                                                tr(
                                                                    int_locale,
                                                                    "Reject",
                                                                    "拒绝",
                                                                ),
                                                                ControlTone::Secondary,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let id = pid_no.clone();
                                                                st_no.update(cx, |s, cx| {
                                                                    s.decide_extension_pair(id, false, cx);
                                                                });
                                                            }),
                                                        ),
                                                )
                                        })),
                                )
                                .child(render_web_research_settings_section(
                                    app_state,
                                    inputs,
                                    palette,
                                    int_locale,
                                    cx,
                                ))
                                .into_any_element()
                            }
                            IntegrationsTab::Endpoints => v_flex()
                                .gap_5()
                                .child(flat_section_heading(
                                    tr(int_locale, "Endpoints & Bypass", "端点与直连绕过"),
                                    Some(tr(
                                        int_locale,
                                        "Registered LLM endpoint allowlist and passthrough bypass domains.",
                                        "已注册的模型端点白名单与直连透传绕过域名。",
                                    )),
                                    palette,
                                ))
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .pb_1()
                                                .text_size(palette.fs(13.0))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(match int_locale {
                                                    Locale::ZhCn => format!(
                                                        "LLM 端点 ({})",
                                                        endpoints.len()
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "LLM Endpoints ({})",
                                                        endpoints.len()
                                                    ),
                                                }),
                                        )
                                        .when(endpoints.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .py_3()
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(tr(
                                                        int_locale,
                                                        "No endpoints loaded from qioqiod.",
                                                        "尚未从 qioqiod 加载端点。",
                                                    )),
                                            )
                                        })
                                        .children(endpoints.into_iter().take(20).map(|ep| {
                                            let eid = ep.id.clone();
                                            let eid_ctx = ep.id.clone();
                                            let hosts_str = ep.hosts.join(", ");
                                            let hosts_copy = hosts_str.clone();
                                            let enabled = ep.enabled;
                                            let st_ep = app_state.clone();
                                            let st_ep_ctx = app_state.clone();
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("int-ep-row-{}", ep.id).into(),
                                                ))
                                                .py_2p5()
                                                .justify_between()
                                                .items_center()
                                                .border_t_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    v_flex()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.0))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(ep.id.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "{} · {}",
                                                                    ep.adapter, hosts_str
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    Switch::new(ElementId::Name(
                                                        format!("int-ep-sw-{}", ep.id).into(),
                                                    ))
                                                    .checked(enabled)
                                                    .on_change(move |v, _, cx| {
                                                        let id = eid.clone();
                                                        let next = *v;
                                                        st_ep.update(cx, |s, cx| {
                                                            s.toggle_gateway_endpoint(id, next, cx);
                                                        });
                                                    }),
                                                )
                                                .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                                                    cx.stop_propagation();
                                                    let st_t = st_ep_ctx.clone();
                                                    let st_c = st_ep_ctx.clone();
                                                    let st_d = st_ep_ctx.clone();
                                                    let id_t = eid_ctx.clone();
                                                    let id_d = eid_ctx.clone();
                                                    let hc = hosts_copy.clone();
                                                    let menu = ContextMenuBuilder::new(format!(
                                                        "gw-ep-{id_t}"
                                                    ))
                                                    .item(
                                                        "ep-toggle",
                                                        if enabled {
                                                            tr(int_locale, "Disable", "停用")
                                                        } else {
                                                            tr(int_locale, "Enable", "启用")
                                                        },
                                                        Some(LucideIcon::Check),
                                                        move |_, cx| {
                                                            let id = id_t.clone();
                                                            st_t.update(cx, |s, cx| {
                                                                s.toggle_gateway_endpoint(
                                                                    id, !enabled, cx,
                                                                );
                                                            });
                                                        },
                                                    )
                                                    .item(
                                                        "ep-copy-hosts",
                                                        tr(int_locale, "Copy hosts", "复制域名"),
                                                        Some(LucideIcon::Copy),
                                                        move |_, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    hc.clone(),
                                                                ),
                                                            );
                                                            st_c.update(cx, |s, cx| {
                                                                s.store.push_toast(
                                                                    ToastLevel::Info,
                                                                    tr(
                                                                        int_locale,
                                                                        "Copied endpoint hosts",
                                                                        "已复制端点域名",
                                                                    ),
                                                                    None,
                                                                );
                                                                cx.notify();
                                                            });
                                                        },
                                                    )
                                                    .separator()
                                                    .danger_item(
                                                        "ep-delete",
                                                        tr(int_locale, "Delete", "删除"),
                                                        Some(LucideIcon::Trash),
                                                        move |_, cx| {
                                                            let id = id_d.clone();
                                                            st_d.update(cx, |s, cx| {
                                                                s.delete_gateway_endpoint(id, cx);
                                                            });
                                                        },
                                                    );
                                                    open_context_menu(
                                                        &st_ep_ctx,
                                                        ev.position,
                                                        menu,
                                                        window,
                                                        cx,
                                                    );
                                                })
                                        })),
                                )
                                .when_some(bypass, |col, snap| {
                                    let custom_rules: Vec<qioqio_contract::api::BypassRule> = snap
                                        .endpoints
                                        .into_iter()
                                        .chain(snap.apps)
                                        .collect();
                                    col.child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "全局绕过主机 ({})",
                                                            snap.global.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Global Bypass Hosts ({})",
                                                            snap.global.len()
                                                        ),
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .py_2p5()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_secondary)
                                                    .child(if snap.global.is_empty() {
                                                        tr(
                                                            int_locale,
                                                            "No global bypass hosts configured.",
                                                            "未配置全局绕过主机。",
                                                        )
                                                        .to_owned()
                                                    } else {
                                                        snap.global.join(" · ")
                                                    }),
                                            )
                                            .when(!custom_rules.is_empty(), |box_el| {
                                                box_el.children(custom_rules.into_iter().map(|br| {
                                                    let bid = br.id.clone();
                                                    let st_b = app_state.clone();
                                                    let label = br
                                                        .host
                                                        .clone()
                                                        .or_else(|| br.app_stable_key.clone())
                                                        .unwrap_or_else(|| br.id.clone());
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("int-bypass-{}", br.id).into(),
                                                        ))
                                                        .py_2()
                                                        .justify_between()
                                                        .items_center()
                                                        .border_t_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.5))
                                                                .text_color(palette.text_primary)
                                                                .child(format!(
                                                                    "{label} · {}",
                                                                    br.id
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(11.5))
                                                                .text_color(palette.text_muted)
                                                                .child(if br.enabled {
                                                                    tr(
                                                                        int_locale,
                                                                        "Active",
                                                                        "已启用",
                                                                    )
                                                                } else {
                                                                    tr(
                                                                        int_locale,
                                                                        "Disabled",
                                                                        "已停用",
                                                                    )
                                                                }),
                                                        )
                                                        .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                                                            cx.stop_propagation();
                                                            let st_rm = st_b.clone();
                                                            let id_rm = bid.clone();
                                                            let menu = ContextMenuBuilder::new(
                                                                format!("gw-bypass-{id_rm}"),
                                                            )
                                                            .danger_item(
                                                                "bypass-remove",
                                                                tr(int_locale, "Remove", "移除"),
                                                                Some(LucideIcon::Trash),
                                                                move |_, cx| {
                                                                    let id = id_rm.clone();
                                                                    st_rm.update(cx, |s, cx| {
                                                                        s.delete_gateway_bypass_rule(
                                                                            id, cx,
                                                                        );
                                                                    });
                                                                },
                                                            );
                                                            open_context_menu(
                                                                &st_b,
                                                                ev.position,
                                                                menu,
                                                                window,
                                                                cx,
                                                            );
                                                        })
                                                }))
                                            }),
                                    )
                                })
                                .into_any_element(),
                        }),
                )
}

