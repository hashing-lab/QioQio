use super::super::*;

fn matches_mcp_query(
    query: &str,
    name: &str,
    source: &str,
    transport: &str,
    endpoint: &str,
    status: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    name.to_ascii_lowercase().contains(query)
        || source.to_ascii_lowercase().contains(query)
        || transport.to_ascii_lowercase().contains(query)
        || endpoint.to_ascii_lowercase().contains(query)
        || status.to_ascii_lowercase().contains(query)
}

fn mcp_status_tone(status: &str, enabled: bool, palette: &DesktopPalette) -> gpui_kit::Hsla {
    if !enabled {
        return palette.text_muted;
    }
    let lower = status.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "connected" | "ready" | "ok" | "online" | "active") {
        palette.success
    } else if lower.contains("err") || lower.contains("fail") || lower.contains("denied") {
        palette.danger
    } else if lower.contains("auth") || lower.contains("pending") || lower.contains("warn") {
        palette.warning
    } else {
        palette.text_secondary
    }
}

/// Standalone `Settings → MCP` page listing all Model Context Protocol servers
/// discovered and governed by `qioqiod`, with in-page search and status indicators.
pub(super) fn render_settings_mcp_tab(
    app_state: &Entity<AppState>,
    mcp_search: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;

    let query_raw = store.mcp_search_query.trim().to_owned();
    let query = query_raw.to_ascii_lowercase();
    let filtering = !query.is_empty();

    let all_mcps = store
        .live_capabilities
        .as_ref()
        .map(|c| c.mcp_servers.clone())
        .unwrap_or_default();
    let total_mcps = all_mcps.len();
    let filtered_mcps: Vec<_> = all_mcps
        .into_iter()
        .filter(|srv| {
            matches_mcp_query(
                &query,
                &srv.name,
                &srv.source_label,
                &srv.transport,
                &srv.command_or_url,
                &srv.connection_status,
            )
        })
        .collect();
    let shown_mcps = filtered_mcps.len();
    let live_err = store.live_integrations_error.clone();
    let gw_connected = store.http_client.gateway_config().is_some();

    let st_start_gw = app_state.clone();
    let st_scan = app_state.clone();
    let st_clear = app_state.clone();
    let search_clear_input = mcp_search.cloned();

    v_flex()
        .w_full()
        .min_w_0()
        .gap_5()
        // Header + Start qioqiod / Scan Gateway actions
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .child(flat_section_heading(
                    "MCP",
                    Some(tr(
                        locale,
                        "Model Context Protocol servers discovered and managed by qioqiod.",
                        "由 qioqiod 发现与管理的 Model Context Protocol 服务器。",
                    )),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_2()
                        .when(!gw_connected, |row| {
                            row.child(
                                action_button(
                                    "set-mcp-start-gw",
                                    tr(locale, "Start qioqiod", "启动 qioqiod"),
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
                                "set-mcp-scan",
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
        .when_some(mcp_search, |col, search_in| {
            col.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .id("set-mcp-search")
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
                                        format!("匹配 {shown_mcps} / {total_mcps} 项")
                                    }
                                    Locale::EnUs => {
                                        format!("Showing {shown_mcps} of {total_mcps}")
                                    }
                                }),
                        )
                    }),
            )
        })
        // Empty search-match state
        .when(filtering && shown_mcps == 0 && total_mcps > 0, |col| {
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
                                "No MCP servers match the current search.",
                                "当前搜索条件下没有匹配的 MCP 服务器。",
                            )),
                    )
                    .child(
                        action_button(
                            "set-mcp-clear-search",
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
                                s.store.mcp_search_query.clear();
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
        // MCP server list
        .when(!(filtering && shown_mcps == 0 && total_mcps > 0), |col| {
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
                            .child(match (locale, filtering && shown_mcps != total_mcps) {
                                (Locale::ZhCn, true) => {
                                    format!("MCP 服务器 ({shown_mcps} / {total_mcps})")
                                }
                                (Locale::ZhCn, false) => format!("MCP 服务器 ({total_mcps})"),
                                (Locale::EnUs, true) => {
                                    format!("MCP Servers ({shown_mcps} / {total_mcps})")
                                }
                                (Locale::EnUs, false) => format!("MCP Servers ({total_mcps})"),
                            }),
                    )
                    .when(total_mcps == 0, |sec| {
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
                                        "No MCP servers detected. Click Scan Gateway after updating local MCP configurations.",
                                        "未检测到 MCP 服务器。更新本地 MCP 配置后可点击“扫描网关”刷新。",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "qioqiod is not connected. Start qioqiod and click Scan Gateway to discover MCP servers.",
                                        "qioqiod 尚未连接，请先启动 qioqiod 并点击“扫描网关”以发现 MCP 服务器。",
                                    )
                                }),
                        )
                    })
                    .children(filtered_mcps.into_iter().map(|srv| {
                        let tone = mcp_status_tone(
                            &srv.connection_status,
                            srv.config_enabled,
                            palette,
                        );
                        let status_text = if !srv.connection_status.trim().is_empty() {
                            srv.connection_status.clone()
                        } else if srv.config_enabled {
                            tr(locale, "Enabled", "已启用").to_owned()
                        } else {
                            tr(locale, "Disabled", "已停用").to_owned()
                        };
                        let endpoint_meta = if srv.transport.trim().is_empty() {
                            srv.command_or_url.clone()
                        } else if srv.command_or_url.trim().is_empty() {
                            srv.transport.clone()
                        } else {
                            format!("{} · {}", srv.transport, srv.command_or_url)
                        };
                        h_flex()
                            .id(ElementId::Name(format!("set-mcp-row-{}", srv.id).into()))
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
                                                    .truncate()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(srv.name),
                                            )
                                            .when(!srv.source_label.trim().is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(srv.source_label),
                                                )
                                            })
                                            .when(!srv.config_enabled, |row| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.bg_surface)
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(tr(locale, "Disabled", "已停用")),
                                                )
                                            }),
                                    )
                                    .when(!endpoint_meta.trim().is_empty(), |c| {
                                        c.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(endpoint_meta),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().size(px(6.5)).rounded_full().bg(tone))
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(tone)
                                            .child(status_text),
                                    ),
                            )
                            .test_support()
                    })),
            )
        })
        .into_any_element()
}
