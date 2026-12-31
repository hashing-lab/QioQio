//! Master-Detail `Settings → MCP` page: local-first Global/Project/External MCP servers,
//! project `.mcp.json` trust banner, active-session reload banner, Gateway MCP integration,
//! scope filters, search, inline enable/disable, and pinned right-hand Inspector.

mod add_modal;
mod inspector;

pub use add_modal::render_mcp_add_modal;

use std::collections::HashSet;

use gpui_kit::FontWeight;
use qioqio_profiles::capabilities::{
    CapabilityScope, CapabilitySourceKind, McpDiscoveryItem, ProjectMcpTrustState,
};

use super::super::*;
use crate::infra::http_client::GatewayMcpSummary;
use crate::state::{CapabilityScopeFilter, McpAddTab, McpProbeState};

fn localized_gateway_mcp_status(raw: &str, enabled: bool, locale: Locale) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return if enabled {
            tr(locale, "Enabled", "已启用").to_owned()
        } else {
            tr(locale, "Disabled", "已停用").to_owned()
        };
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "connected" => tr(locale, "Connected", "已连接").to_owned(),
        "disconnected" => tr(locale, "Disconnected", "未连接").to_owned(),
        "ready" => tr(locale, "Ready", "已就绪").to_owned(),
        "online" => tr(locale, "Online", "在线").to_owned(),
        "active" => tr(locale, "Active", "运行中").to_owned(),
        "pending" => tr(locale, "Pending", "待处理").to_owned(),
        "error" | "failed" => tr(locale, "Error", "异常").to_owned(),
        "disabled" => tr(locale, "Disabled", "已停用").to_owned(),
        _ => trimmed.to_owned(),
    }
}

pub(super) fn friendly_mcp_transport(kind: qioqio_profiles::capabilities::McpTransportKind) -> &'static str {
    use qioqio_profiles::capabilities::McpTransportKind;
    match kind {
        McpTransportKind::Stdio => "stdio",
        McpTransportKind::StreamableHttp => "Streamable HTTP",
        McpTransportKind::Sse => "SSE",
    }
}

pub(super) fn friendly_mcp_transport_str(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stdio" => "stdio".to_owned(),
        "streamable_http" | "streamable-http" | "http" => "Streamable HTTP".to_owned(),
        "sse" => "SSE".to_owned(),
        other => other.to_owned(),
    }
}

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

fn matches_scope_filter(kind: &CapabilitySourceKind, filter: CapabilityScopeFilter) -> bool {
    match filter {
        CapabilityScopeFilter::All => true,
        CapabilityScopeFilter::Global => matches!(kind, CapabilitySourceKind::QioQioGlobal),
        CapabilityScopeFilter::Project => matches!(kind, CapabilitySourceKind::QioQioProject),
        CapabilityScopeFilter::External => matches!(kind, CapabilitySourceKind::ExternalReadOnly),
    }
}

pub(super) fn mcp_status_tone(
    status: &str,
    enabled: bool,
    palette: &DesktopPalette,
) -> gpui_kit::Hsla {
    if !enabled {
        return palette.text_muted;
    }
    let lower = status.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "connected" | "ready" | "ok" | "online" | "active"
    ) {
        palette.success
    } else if lower.contains("err") || lower.contains("fail") || lower.contains("denied") {
        palette.danger
    } else if lower.contains("auth")
        || lower.contains("pending")
        || lower.contains("warn")
        || lower.contains("untrust")
    {
        palette.warning
    } else {
        palette.text_secondary
    }
}

/// Selected target in the MCP Inspector (either a local/external SSOT entry or a Gateway-only entry).
#[derive(Clone)]
pub(super) enum SelectedMcpTarget {
    Managed(Box<McpDiscoveryItem>, Box<Option<GatewayMcpSummary>>),
    GatewayOnly(Box<GatewayMcpSummary>),
}

/// Full-height Master-Detail `Settings → MCP` surface.
pub(in crate::ui::workspace_views::settings) fn render_settings_mcp_tab(
    app_state: &Entity<AppState>,
    mcp_search: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;
    let (pad_x, inspector_w, narrow_hide_empty) =
        responsive_master_detail_metrics(window, store.sidebar_open);

    let query_raw = store.mcp_search_query.trim().to_owned();
    let query = query_raw.to_ascii_lowercase();
    let filtering = !query.is_empty();
    let scope_filter = store.capabilities_ui.mcp_scope_filter;
    let probe_states = store.capabilities_ui.mcp_probe_states.clone();
    let session_dirty = store.capabilities_ui.mcp_active_session_dirty;

    let catalog = store.capabilities_ui.mcp_catalog.clone();
    let project_trust = catalog.project_trust.clone();
    let all_local = catalog.servers;
    let filtered_local: Vec<McpDiscoveryItem> = all_local
        .iter()
        .filter(|srv| matches_scope_filter(&srv.source_kind, scope_filter))
        .filter(|srv| {
            let ep = srv.config.endpoint_display();
            let status = if srv.config.disabled {
                "disabled"
            } else if !srv.trusted && srv.scope == Some(CapabilityScope::Project) {
                "untrusted"
            } else {
                "enabled"
            };
            matches_mcp_query(
                &query,
                &srv.config.name,
                &srv.source_label,
                srv.config.transport.as_str(),
                &ep,
                status,
            )
        })
        .cloned()
        .collect();

    let all_gw = store
        .live_capabilities
        .as_ref()
        .map(|c| c.mcp_servers.clone())
        .unwrap_or_default();
    let filtered_gw: Vec<GatewayMcpSummary> = all_gw
        .iter()
        .filter(|_| {
            matches!(
                scope_filter,
                CapabilityScopeFilter::All | CapabilityScopeFilter::External
            )
        })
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
        .cloned()
        .collect();

    let selected_key = store.capabilities_ui.mcp_selected_key.clone();
    let selected_target: Option<SelectedMcpTarget> = selected_key
        .as_deref()
        .and_then(|k| {
            if let Some(item) = all_local.iter().find(|s| s.key == k) {
                let gw_match = all_gw
                    .iter()
                    .find(|g| g.name.eq_ignore_ascii_case(&item.config.name))
                    .cloned();
                Some(SelectedMcpTarget::Managed(
                    Box::new(item.clone()),
                    Box::new(gw_match),
                ))
            } else if let Some(gw_id) = k.strip_prefix("gw:") {
                all_gw
                    .iter()
                    .find(|g| g.id == gw_id)
                    .cloned()
                    .map(|g| SelectedMcpTarget::GatewayOnly(Box::new(g)))
            } else {
                None
            }
        })
        .or_else(|| {
            filtered_local.first().map(|item| {
                let gw_match = all_gw
                    .iter()
                    .find(|g| g.name.eq_ignore_ascii_case(&item.config.name))
                    .cloned();
                SelectedMcpTarget::Managed(Box::new(item.clone()), Box::new(gw_match))
            })
        })
        .or_else(|| {
            filtered_gw
                .first()
                .cloned()
                .map(|g| SelectedMcpTarget::GatewayOnly(Box::new(g)))
        });

    let active_sel_key = match &selected_target {
        Some(SelectedMcpTarget::Managed(item, _)) => Some(item.key.clone()),
        Some(SelectedMcpTarget::GatewayOnly(gw)) => Some(format!("gw:{}", gw.id)),
        None => None,
    };

    let untrusted_project_preview: Vec<String> = all_local
        .iter()
        .filter(|srv| !srv.trusted && srv.scope == Some(CapabilityScope::Project))
        .take(3)
        .map(|srv| {
            let ep = srv.config.endpoint_display();
            if ep.is_empty() {
                srv.config.name.clone()
            } else {
                format!("{} ({ep})", srv.config.name)
            }
        })
        .collect();

    let total_all = all_local.len() + all_gw.len();
    let shown_all = filtered_local.len() + filtered_gw.len();
    let live_err = store.live_integrations_error.clone();
    let gw_connected = store.http_client.gateway_config().is_some();

    let st_add = app_state.clone();
    let st_import = app_state.clone();
    let st_start_gw = app_state.clone();
    let st_scan = app_state.clone();
    let st_clear = app_state.clone();
    let st_trust = app_state.clone();
    let st_revoke = app_state.clone();
    let st_reload_session = app_state.clone();
    let search_clear_input = mcp_search.cloned();

    let scope_tabs = {
        let st_scope = app_state.clone();
        let selected_idx = match scope_filter {
            CapabilityScopeFilter::All => 0,
            CapabilityScopeFilter::Global => 1,
            CapabilityScopeFilter::Project => 2,
            CapabilityScopeFilter::External => 3,
        };
        segmented_control(
            "set-mcp-scope",
            vec![
                SegmentedOption {
                    id: "set-mcp-scope-all".into(),
                    label: tr(locale, "All", "全部").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-mcp-scope-global".into(),
                    label: tr(locale, "Global", "全局").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-mcp-scope-project".into(),
                    label: tr(locale, "Project", "项目").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "set-mcp-scope-external".into(),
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
                    s.store.capabilities_ui.mcp_scope_filter = next;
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
        .id("set-mcp-master-scroll")
        .gap_4()
        // Header + Add / Import / Scan actions
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .gap_3()
                .flex_wrap()
                .child(flat_section_heading(
                    "MCP",
                    Some(tr(
                        locale,
                        "Manage local, project, and external MCP tool servers. Secrets stay in private local storage.",
                        "管理本地、项目与外部 MCP 工具服务器，凭据仅保存在本机私有存储。",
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
                                "set-mcp-add",
                                tr(locale, "+ Add MCP", "+ 添加 MCP"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_add.update(cx, |s, cx| {
                                    s.store.open_mcp_add_modal(McpAddTab::Form);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-mcp-import-json",
                                tr(locale, "Import JSON", "导入 JSON"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_import.update(cx, |s, cx| {
                                    s.store.open_mcp_add_modal(McpAddTab::JsonImport);
                                    cx.notify();
                                });
                            }),
                        )
                        .when(!gw_connected, |row| {
                            row.child(
                                action_button(
                                    "set-mcp-start-gw",
                                    tr(locale, "Start qioqiod", "启动 qioqiod"),
                                    ControlTone::Secondary,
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
                                tr(locale, "Scan", "扫描"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_scan.update(cx, |s, cx| {
                                    s.store.refresh_capabilities_catalog();
                                    if s.store.http_client.gateway_config().is_some() {
                                        s.scan_gateway_capabilities(cx);
                                    } else {
                                        cx.notify();
                                    }
                                });
                            }),
                        ),
                ),
        )
        // Project `.mcp.json` trust status banner
        .when_some(project_trust, |col, trust| match trust {
            ProjectMcpTrustState::Untrusted { server_count, .. }
            | ProjectMcpTrustState::ChangedSinceTrust { server_count, .. } => {
                let preview_line = if untrusted_project_preview.is_empty() {
                    None
                } else {
                    Some(match locale {
                        Locale::ZhCn => {
                            format!("待审核项：{}", untrusted_project_preview.join(" · "))
                        }
                        Locale::EnUs => {
                            format!("Pending review: {}", untrusted_project_preview.join(" · "))
                        }
                    })
                };
                col.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .rounded_lg()
                        .bg(palette.warning.opacity(0.10))
                        .border_1()
                        .border_color(palette.warning.opacity(0.32))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_start()
                                .gap_2()
                                .child(
                                    div().pt(px(2.0)).child(
                                        Icon::new(LucideIcon::ShieldAlert)
                                            .size(palette.icon(14.0))
                                            .text_color(palette.warning),
                                    ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_primary)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "当前项目存在未信任或已变更的 .mcp.json（{server_count} 个服务器）。核对下方命令后再信任，未信任前不会加载。"
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "Project .mcp.json ({server_count} server(s)) is untrusted or changed. Review the command(s) below before trusting."
                                                    ),
                                                }),
                                        )
                                        .when_some(preview_line, |c, line| {
                                            c.child(
                                                div()
                                                    .truncate()
                                                    .font_family(palette.mono_font_family)
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_secondary)
                                                    .child(line),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            action_button(
                                "set-mcp-trust-project",
                                tr(locale, "Trust Project .mcp.json", "信任项目 .mcp.json"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_trust.update(cx, |s, cx| {
                                    s.trust_active_project_mcp(cx);
                                });
                            }),
                        ),
                )
            }
            ProjectMcpTrustState::TrustedByLedger { .. } => col.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .rounded_md()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                locale,
                                "Project .mcp.json is verified by your local trust ledger.",
                                "当前项目 .mcp.json 已通过本机信任账本校验。",
                            )),
                    )
                    .child(
                        action_button(
                            "set-mcp-revoke-trust",
                            tr(locale, "Revoke Trust", "撤销信任"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_revoke.update(cx, |s, cx| {
                                s.revoke_active_project_mcp_trust(cx);
                            });
                        }),
                    ),
            ),
            _ => col,
        })
        // Active session MCP reload banner
        .when(session_dirty, |col| {
            col.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .rounded_lg()
                    .bg(palette.accent_soft)
                    .border_1()
                    .border_color(palette.accent.opacity(0.30))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_primary)
                            .child(tr(
                                locale,
                                "MCP config changed. New sessions pick it up automatically; reload active session between turns to apply now.",
                                "MCP 配置已更新。新会话将自动生效；点击右侧按钮可在回合间隙重载当前活跃会话的 MCP 工具。",
                            )),
                    )
                    .child(
                        action_button(
                            "set-mcp-reload-session",
                            tr(locale, "Reload Active Session", "重载当前会话 MCP"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_reload_session.update(cx, |s, cx| {
                                s.reload_active_session_mcp(cx);
                            });
                        }),
                    ),
            )
        })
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
                .when_some(mcp_search, |row, search_in| {
                    row.child(
                        h_flex()
                            .flex_1()
                            .min_w(px(140.0))
                            .max_w(px(300.0))
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("set-mcp-search")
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
                                "No MCP servers match the current filter.",
                                "当前筛选条件下没有匹配的 MCP 服务器。",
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
                                s.store.capabilities_ui.mcp_scope_filter =
                                    CapabilityScopeFilter::All;
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
        // Local & Managed MCP rows + Gateway MCP rows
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
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(match locale {
                                Locale::ZhCn => {
                                    format!("本地与受管 MCP ({})", filtered_local.len())
                                }
                                Locale::EnUs => {
                                    format!("Managed & Local MCP ({})", filtered_local.len())
                                }
                            }),
                    )
                    .when(filtered_local.is_empty(), |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .py_3()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No local MCP servers yet. Click + Add MCP or Import JSON to configure one.",
                                    "暂无本地配置的 MCP 服务器。点击“+ 添加 MCP”或“导入 JSON”即可快速添加。",
                                )),
                        )
                    })
                    .children({
                        let mut seen_local_names: HashSet<String> = HashSet::new();
                        let local_sel_key = active_sel_key.clone();
                        filtered_local.into_iter().map(move |item| {
                        let is_selected = local_sel_key.as_deref() == Some(item.key.as_str());
                        let row_key = item.key.clone();
                        let local_row_id = if seen_local_names.insert(item.config.name.clone()) {
                            format!("set-mcp-local-row-{}", item.config.name)
                        } else {
                            format!("set-mcp-local-row-{}", item.key)
                        };
                        let srv_name = item.config.name.clone();
                        let st_select = app_state.clone();
                        let st_toggle = app_state.clone();
                        let enabled = !item.config.disabled;
                        let probe_badge = match probe_states.get(&item.key) {
                            Some(McpProbeState::Testing) => Some((
                                tr(locale, "Testing…", "探测中…").to_owned(),
                                palette.warning,
                            )),
                            Some(McpProbeState::Ok(p)) => Some((
                                match locale {
                                    Locale::ZhCn => {
                                        format!("{} 个工具 · {}ms", p.tools.len(), p.latency_ms)
                                    }
                                    Locale::EnUs => {
                                        format!("{} tools · {}ms", p.tools.len(), p.latency_ms)
                                    }
                                },
                                palette.success,
                            )),
                            Some(McpProbeState::Err(_)) => Some((
                                tr(locale, "Error", "失败").to_owned(),
                                palette.danger,
                            )),
                            None => None,
                        };
                        let ep = item.config.endpoint_display();
                        let row_bg = if is_selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::Hsla::transparent_black()
                        };
                        h_flex()
                            .id(ElementId::Name(local_row_id.into()))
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
                                    s.store.capabilities_ui.mcp_selected_key = Some(k);
                                    s.store.capabilities_ui.confirm_delete_mcp = None;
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
                                                    .text_color(if enabled {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .child(item.config.name.clone()),
                                            )
                                            .child(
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
                                                    .child(item.source_label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(palette.fonts.micro)
                                                    .font_family(palette.mono_font_family)
                                                    .text_color(palette.text_muted)
                                                    .child(friendly_mcp_transport(
                                                        item.config.transport,
                                                    )),
                                            )
                                            .when(!item.trusted && !item.read_only, |r| {
                                                r.child(crate::ui::controls::status_label(
                                                    if enabled {
                                                        tr(
                                                            locale,
                                                            "Untrusted · Not loaded",
                                                            "未信任 · 暂不加载",
                                                        )
                                                    } else {
                                                        tr(locale, "Untrusted", "未信任")
                                                    },
                                                    palette.warning,
                                                    palette.warning,
                                                    palette,
                                                ))
                                            }),
                                    )
                                    .when(!ep.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .font_family(palette.mono_font_family)
                                                .text_color(palette.text_muted)
                                                .child(ep),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("set-mcp-local-actions-{}", item.key).into(),
                                    ))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .when_some(probe_badge, |r, (label, color)| {
                                        r.child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(color)
                                                .child(label),
                                        )
                                    })
                                    .when_some(item.scope, |r, scope| {
                                        r.child(
                                            Switch::new(ElementId::Name(
                                                format!("set-mcp-toggle-{}", item.key).into(),
                                            ))
                                            .checked(enabled)
                                            .small()
                                            .on_click(move |checked, _, cx| {
                                                let n = srv_name.clone();
                                                st_toggle.update(cx, |s, cx| {
                                                    s.toggle_mcp_enabled(scope, n, *checked, cx);
                                                });
                                            }),
                                        )
                                    }),
                            )
                            .test_support()
                        })
                    }),
            )
            // Gateway-discovered MCP list (preserving `set-mcp-row-<id>`)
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
                                    format!("网关发现的 MCP ({})", filtered_gw.len())
                                }
                                Locale::EnUs => {
                                    format!("Gateway Discovered MCP ({})", filtered_gw.len())
                                }
                            }),
                    )
                    .when(filtered_gw.is_empty(), |sec| {
                        sec.child(
                            div()
                                .w_full()
                                .py_2()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(if gw_connected {
                                    tr(
                                        locale,
                                        "No Gateway MCP servers discovered yet. Click Scan to refresh.",
                                        "暂未从网关发现 MCP 服务器，可点击“扫描”刷新。",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "qioqiod is offline. Local MCP servers above work directly in Harness sessions.",
                                        "qioqiod 未连接。上方本地 MCP 配置可直接在 Harness 会话中生效。",
                                    )
                                }),
                        )
                    })
                    .children(filtered_gw.into_iter().map(|srv| {
                        let gw_key = format!("gw:{}", srv.id);
                        let is_selected = active_sel_key.as_deref() == Some(gw_key.as_str());
                        let st_sel = app_state.clone();
                        let tone = mcp_status_tone(
                            &srv.connection_status,
                            srv.config_enabled,
                            palette,
                        );
                        let status_text = localized_gateway_mcp_status(
                            &srv.connection_status,
                            srv.config_enabled,
                            locale,
                        );
                        let trp_label = friendly_mcp_transport_str(&srv.transport);
                        let endpoint_meta = if trp_label.trim().is_empty() {
                            srv.command_or_url.clone()
                        } else if srv.command_or_url.trim().is_empty() {
                            trp_label
                        } else {
                            format!("{trp_label} · {}", srv.command_or_url)
                        };
                        h_flex()
                            .id(ElementId::Name(format!("set-mcp-row-{}", srv.id).into()))
                            .w_full()
                            .min_w_0()
                            .px_2p5()
                            .py_2()
                            .gap_3()
                            .rounded_md()
                            .bg(if is_selected {
                                palette.bg_row_active
                            } else {
                                gpui_kit::Hsla::transparent_black()
                            })
                            .when(!is_selected, |row| row.hover(|s| s.bg(palette.bg_row_hover)))
                            .cursor_pointer()
                            .justify_between()
                            .items_center()
                            .on_click(move |_, _, cx| {
                                let k = gw_key.clone();
                                st_sel.update(cx, |s, cx| {
                                    s.store.capabilities_ui.mcp_selected_key = Some(k);
                                    s.store.capabilities_ui.confirm_delete_mcp = None;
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
                                            .gap_2()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(FontWeight::MEDIUM)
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
                                crate::ui::controls::status_label(
                                    status_text,
                                    tone,
                                    tone,
                                    palette,
                                )
                                .flex_shrink_0(),
                            )
                            .test_support()
                    })),
            )
        });

    let hide_empty_inspector = narrow_hide_empty && selected_target.is_none();
    let inspector_pane = (!hide_empty_inspector).then(|| {
        inspector::render_mcp_inspector(
            app_state,
            selected_target.as_ref(),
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
