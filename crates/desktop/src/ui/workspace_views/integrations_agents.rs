use super::*;

fn agent_kind_label(kind: qioqio_contract::api::AgentKind, locale: Locale) -> &'static str {
    use qioqio_contract::api::AgentKind;
    match kind {
        AgentKind::App => tr(locale, "Desktop App", "桌面应用"),
        AgentKind::Cli => "CLI",
        AgentKind::Web => tr(locale, "Web", "网页端"),
        AgentKind::Custom => tr(locale, "Custom", "自定义"),
        AgentKind::Unknown => tr(locale, "Other", "其他"),
    }
}

pub(super) fn render_integrations_agents_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let int_locale = store.active_locale();
    let agents = store.live_agents.clone();
    let mut acp_backends = store.local_acp_backends.clone();
    acp_backends.sort_by_key(|item| !(item.installed || item.via_npx_fallback));
    let acp_model_counts: std::collections::HashMap<AgentBackend, usize> = acp_backends
        .iter()
        .map(|i| (i.backend, store.acp_probed_model_count(i.backend)))
        .collect();
    let active_backend = store.active_agent_backend;
    let gw_offline = store.http_client.gateway_config().is_none();
    let st_start_gw = app_state.clone();
    let st_refresh = app_state.clone();

    let st_rescan_acp = app_state.clone();
    v_flex()
        .gap_6()
        .child(
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(flat_section_heading(
                                    t(int_locale, UiText::AcpAgentsTitle),
                                    Some(t(int_locale, UiText::AcpAgentsSub)),
                                    palette,
                                )),
                        )
                        .child(
                            action_button(
                                "int-acp-rescan",
                                t(int_locale, UiText::AcpRescanPath),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_rescan_acp.update(cx, |s, cx| {
                                        s.refresh_local_acp_backends(cx);
                                    });
                                }),
                        ),
                )
                .child(
                    settings_group_card(palette)
                        .children({
                            let mut latest_group = None;
                            acp_backends.into_iter().map(move |item| {
                            let b = item.backend;
                            let available = item.installed || item.via_npx_fallback;
                            let starts_group = latest_group != Some(available);
                            latest_group = Some(available);
                            let is_active = b == active_backend;
                            let model_count = acp_model_counts.get(&b).copied().unwrap_or(0);
                            let st_use = app_state.clone();
                            let st_reprobe = app_state.clone();
                            let (dot_color, status_text) = if item.installed {
                                (palette.success, tr(int_locale, "Installed", "已安装"))
                            } else if item.via_npx_fallback {
                                (palette.warning, tr(int_locale, "Available via npx", "可通过 npx 使用"))
                            } else {
                                (palette.text_muted, tr(int_locale, "Not installed", "未安装"))
                            };
                            let detail_line = if item.installed {
                                item.binary_path.as_ref().map_or_else(
                                    || b.command_summary().to_owned(),
                                    |path| format!("{} · {}", b.command_summary(), path.display()),
                                )
                            } else {
                                b.install_hint().to_owned()
                            };
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .border_b_1()
                                .border_color(palette.border_subtle)
                                .when(starts_group, |group| {
                                    group.child(
                                        div()
                                            .pt_3()
                                            .pb_1()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child(if available {
                                                tr(int_locale, "Available", "可用")
                                            } else {
                                                tr(int_locale, "Needs installation", "待安装")
                                            }),
                                    )
                                })
                                .child(
                            h_flex()
                                .py_3()
                                .gap_3()
                                .justify_between()
                                .items_center()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            div()
                                                .w(px(36.0))
                                                .h(px(36.0))
                                                .flex_shrink_0()
                                                .rounded_lg()
                                                .bg(palette.bg_surface)
                                                .border_1()
                                                .border_color(palette.border)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(render_agent_runtime_icon(
                                                    b,
                                                    palette.icon(17.5),
                                                    palette,
                                                )),
                                        )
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
                                                                .text_size(palette.fs(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(b.display_name()),
                                                        )
                                                        .child(crate::ui::controls::status_label(
                                                            status_text,
                                                            palette.text_muted,
                                                            dot_color,
                                                            palette,
                                                        )),
                                                )
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_shrink_0()
                                        .when(available && b != AgentBackend::Native && model_count > 0, |r| {
                                            r.child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("int-acp-models-{b:?}").into(),
                                                    ))
                                                    .px_1()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "{model_count} {}",
                                                        t(int_locale, UiText::AcpModelsReady)
                                                    ))
                                                    .test_support(),
                                            )
                                        })
                                        .when(available && b != AgentBackend::Native, |r| {
                                            r.child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("int-acp-reprobe-{b:?}").into(),
                                                    ),
                                                    t(int_locale, UiText::AcpReprobeModels),
                                                    ControlTone::Ghost,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    st_reprobe.update(cx, |s, cx| {
                                                        s.probe_acp_models_for_backend(b, true, cx);
                                                    });
                                                }),
                                            )
                                        })
                                        .when(available || is_active, |r| r.child(if is_active {
                                            div()
                                                .px_2()
                                                .text_size(palette.fs(12.0))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.accent)
                                                .child(t(int_locale, UiText::AcpActive))
                                                .into_any_element()
                                        } else {
                                            action_button(
                                                ElementId::Name(
                                                    format!("int-acp-use-{b:?}").into(),
                                                ),
                                                t(int_locale, UiText::AcpUse),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_use.update(cx, |s, cx| {
                                                    if s.store.request_agent_backend_switch(b) {
                                                        s.probe_acp_models_for_backend(b, false, cx);
                                                        if let Some(tid) = s.store.active_thread_id.clone() {
                                                            s.sync_bound_schedules_from_thread(&tid, cx);
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .into_any_element()
                                        })),
                                )
                                )
                                .child(super::details::Details::new(
                                    ElementId::Name(format!("int-acp-detail-{b:?}").into()),
                                    if item.installed {
                                        tr(int_locale, "Details", "详情")
                                    } else {
                                        tr(int_locale, "Installation", "安装说明")
                                    },
                                    div()
                                        .id(ElementId::Name(format!("int-acp-detail-body-{b:?}").into()))
                                        .mb_3()
                                        .px_3()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .test_support()
                                        .child(detail_line),
                                    palette,
                                ))
                        })}),
                ),
        )
        .child(
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(flat_section_heading(
                                    tr(
                                        int_locale,
                                        "Observed Local Tools",
                                        "已观测的本地工具",
                                    ),
                                    Some(tr(
                                        int_locale,
                                        "Discovered local CLI, Desktop, and Web AI tools observed by qioqiod.",
                                        "qioqiod 自动探测到的本地 CLI、桌面端与 Web AI 工具。",
                                    )),
                                    palette,
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .when(gw_offline, |row| {
                                    row.child(
                                        action_button(
                                            "int-agents-start-gw",
                                            tr(int_locale, "Start qioqiod", "启动 qioqiod"),
                                            ControlTone::Primary,
                                            ControlSize::Default,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_start_gw.update(cx, |s, cx| {
                                                s.start_or_connect_qioqiod(cx);
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        "int-agents-refresh",
                                        tr(
                                            int_locale,
                                            "Refresh",
                                            "刷新",
                                        ),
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
                    v_flex()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .when(agents.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_6()
                                    .text_size(palette.fs(13.0))
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        int_locale,
                                        "No external agents discovered by qioqiod yet.",
                                        "qioqiod 暂未发现外部 Agent。",
                                    )),
                            )
                        })
                        .children(agents.into_iter().map(|agent| {
                            let state_text = if agent.running {
                                tr(int_locale, "Running", "运行中")
                            } else if agent.executable_exists.unwrap_or(false) {
                                tr(int_locale, "Installed", "已安装")
                            } else {
                                tr(
                                    int_locale,
                                    "Config detected",
                                    "检测到配置",
                                )
                            };
                            let model_note = agent
                                .current_model
                                .as_deref()
                                .map(|m| format!(" · {m}"))
                                .unwrap_or_default();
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
                                                .child(agent.name),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{}{model_note} · {}",
                                                    agent_kind_label(agent.kind, int_locale),
                                                    agent.path
                                                )),
                                        ),
                                )
                                .child(
                                    crate::ui::controls::status_label(
                                        state_text,
                                        palette.text_secondary,
                                        if agent.running {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        },
                                        palette,
                                    )
                                    .flex_shrink_0(),
                                )
                        })),
                ),
        )
        .into_any_element()

}
