use super::*;

pub(super) fn render_integrations_agents_tab(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let int_locale = store.active_locale();
    let agents = store.live_agents.clone();
    let acp_backends = store.local_acp_backends.clone();
    let acp_model_counts: std::collections::HashMap<AgentBackend, usize> = acp_backends
        .iter()
        .map(|i| (i.backend, store.acp_probed_model_count(i.backend)))
        .collect();
    let active_backend = store.active_agent_backend;
    let st_refresh = app_state.clone();

    let st_rescan_acp = app_state.clone();
    v_flex()
        .gap_6()
        .child(
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(flat_section_heading(
                            t(int_locale, UiText::AcpAgentsTitle),
                            Some(t(int_locale, UiText::AcpAgentsSub)),
                            palette,
                        ))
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
                        .children(acp_backends.into_iter().map(|item| {
                            let b = item.backend;
                            let is_active = b == active_backend;
                            let model_count = acp_model_counts.get(&b).copied().unwrap_or(0);
                            let st_use = app_state.clone();
                            let st_reprobe = app_state.clone();
                            let (dot_color, status_text) = if item.installed {
                                (
                                    palette.success,
                                    tr(int_locale, "Installed", "已安装"),
                                )
                            } else if item.via_npx_fallback {
                                (
                                    palette.warning,
                                    tr(
                                        int_locale,
                                        "npx fallback",
                                        "npx 回退可用",
                                    ),
                                )
                            } else {
                                (
                                    palette.text_muted,
                                    tr(
                                        int_locale,
                                        "Not installed",
                                        "未安装",
                                    ),
                                )
                            };
                            let detail_line = item
                                .binary_path
                                .as_ref()
                                .map(|p| format!("{} · {}", b.command_summary(), p.display()))
                                .unwrap_or_else(|| format!("{} · {}", b.command_summary(), b.install_hint()));
                            h_flex()
                                .py_3()
                                .gap_3()
                                .justify_between()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border_subtle)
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
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .w(px(6.0))
                                                                        .h(px(6.0))
                                                                        .rounded_full()
                                                                        .bg(dot_color),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(status_text),
                                                                ),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.5))
                                                        .text_color(palette.text_muted)
                                                        .truncate()
                                                        .child(detail_line),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_shrink_0()
                                        .when(b != AgentBackend::Native && model_count > 0, |r| {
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
                                        .when(b != AgentBackend::Native, |r| {
                                            r.child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("int-acp-reprobe-{b:?}").into(),
                                                    ),
                                                    t(int_locale, UiText::AcpReprobeModels),
                                                    ControlTone::Secondary,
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
                                        .child(if is_active {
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
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_use.update(cx, |s, cx| {
                                                    if s.store.request_agent_backend_switch(b) {
                                                        s.probe_acp_models_for_backend(b, false, cx);
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .into_any_element()
                                        }),
                                )
                        })),
                ),
        )
        .child(
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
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
                        ))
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
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{:?}{model_note} · {}",
                                                    agent.kind, agent.path
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(if agent.running {
                                                    palette.success
                                                } else {
                                                    palette.text_muted
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_secondary)
                                                .child(state_text),
                                        ),
                                )
                        })),
                ),
        )
        .into_any_element()

}
