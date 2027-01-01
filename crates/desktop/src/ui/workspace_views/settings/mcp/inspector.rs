//! Pinned right-hand MCP Server Inspector: live connection test, discovered tools/resources/prompts,
//! `0600` private env/header secrets manager, ACP `targetAgents` passthrough, and Gateway controls.

use gpui_kit::FontWeight;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use qioqio_profiles::capabilities::{
    CapabilityScope, McpServerRecord, McpTransportKind,
};

use super::{SelectedMcpTarget, friendly_mcp_transport, friendly_mcp_transport_str};
use super::super::super::*;
use crate::state::{ACP_TARGET_AGENT_OPTIONS, McpProbeState};

pub(super) fn render_mcp_inspector(
    app_state: &Entity<AppState>,
    selected: Option<&SelectedMcpTarget>,
    inspector_w: gpui_kit::Pixels,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;
    let has_workdir = store.active_workdir().is_some();
    let gw_connected = store.http_client.gateway_config().is_some();
    let secret_gen = store.capabilities_ui.mcp_secret_gen;
    let confirm_delete = store.capabilities_ui.confirm_delete_mcp.clone();

    let Some(target) = selected else {
        return crate::ui::controls::round_window_bottom_corners(
            v_flex()
                .w(inspector_w)
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .border_l_1()
                .border_color(palette.border_subtle)
                .bg(palette.bg_surface),
            false,
            true,
            window,
            cx,
        )
            .p_5()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(LucideIcon::Puzzle)
                    .size(palette.icon(24.0))
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_muted)
                    .child(tr(
                        locale,
                        "Select an MCP server to inspect tools, secrets, or test connection.",
                        "选择一个 MCP 服务器以测试连接、管理凭据或查看工具列表。",
                    )),
            )
            .into_any_element();
    };

    match target {
        SelectedMcpTarget::GatewayOnly(gw) => {
            let gw = (**gw).clone();
            let rec_for_copy = McpServerRecord {
                name: gw.name.clone(),
                transport: McpTransportKind::parse_str(&gw.transport)
                    .unwrap_or(McpTransportKind::Stdio),
                command: if McpTransportKind::parse_str(&gw.transport)
                    .unwrap_or(McpTransportKind::Stdio)
                    == McpTransportKind::Stdio
                {
                    Some(gw.command_or_url.clone())
                } else {
                    None
                },
                args: gw.args.clone(),
                url: if McpTransportKind::parse_str(&gw.transport)
                    .unwrap_or(McpTransportKind::Stdio)
                    != McpTransportKind::Stdio
                {
                    Some(gw.command_or_url.clone())
                } else {
                    None
                },
                env_keys: gw.env_keys.clone(),
                ..Default::default()
            };
            let st_copy_g = app_state.clone();
            let st_auth = app_state.clone();
            let st_conn = app_state.clone();
            let st_disc = app_state.clone();
            let st_ref = app_state.clone();
            let gw_id_auth = gw.id.clone();
            let gw_id_conn = gw.id.clone();
            let gw_id_disc = gw.id.clone();
            let gw_id_ref = gw.id.clone();
            let is_connected = matches!(
                gw.connection_status.to_ascii_lowercase().as_str(),
                "connected" | "ready" | "online"
            );

            crate::ui::controls::round_window_bottom_corners(
                v_flex()
                    .w(inspector_w)
                    .flex_shrink_0()
                    .h_full()
                    .min_h_0()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .bg(palette.bg_surface),
                false,
                true,
                window,
                cx,
            )
            .overflow_y_scrollbar()
            .id("set-mcp-gw-inspector-scroll")
                .p_5()
                .gap_4()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(gw.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_family(palette.mono_font_family)
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "{} · {}",
                                    friendly_mcp_transport_str(&gw.transport),
                                    gw.command_or_url
                                )),
                        ),
                )
                .when(gw_connected, |col| {
                    col.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .when(!gw.authorized, |r| {
                                r.child(
                                    action_button(
                                        "mcp-gw-authorize",
                                        tr(locale, "Authorize", "授权"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = gw_id_auth.clone();
                                        st_auth.update(cx, |s, cx| {
                                            s.run_gateway_mcp_action(
                                                id,
                                                "authorize",
                                                serde_json::json!({ "authorized": true }),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            })
                            .when(!is_connected, |r| {
                                r.child(
                                    action_button(
                                        "mcp-gw-connect",
                                        tr(locale, "Connect", "连接"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = gw_id_conn.clone();
                                        st_conn.update(cx, |s, cx| {
                                            s.run_gateway_mcp_action(
                                                id,
                                                "connect",
                                                serde_json::json!({}),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            })
                            .when(is_connected, |r| {
                                r.child(
                                    action_button(
                                        "mcp-gw-disconnect",
                                        tr(locale, "Disconnect", "断开"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = gw_id_disc.clone();
                                        st_disc.update(cx, |s, cx| {
                                            s.run_gateway_mcp_action(
                                                id,
                                                "disconnect",
                                                serde_json::json!({}),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "mcp-gw-refresh",
                                        tr(locale, "Refresh Tools", "刷新工具"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = gw_id_ref.clone();
                                        st_ref.update(cx, |s, cx| {
                                            s.run_gateway_mcp_action(
                                                id,
                                                "refresh",
                                                serde_json::json!({}),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            }),
                    )
                })
                .child(
                    action_button(
                        "mcp-gw-copy-qioqio",
                        tr(locale, "Import into QioQio (Global)", "导入到 QioQio 全局配置"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let rec = rec_for_copy.clone();
                        st_copy_g.update(cx, |s, cx| {
                            s.copy_external_mcp(rec, CapabilityScope::Global, cx);
                        });
                    }),
                )
                .when_some(gw.last_error.clone(), |col, err| {
                    col.child(
                        div()
                            .p_2p5()
                            .rounded_md()
                            .bg(palette.danger.opacity(0.08))
                            .border_1()
                            .border_color(palette.danger.opacity(0.24))
                            .text_size(palette.fonts.xs)
                            .text_color(palette.danger)
                            .child(err),
                    )
                })
                .when(!gw.declared_tools.is_empty(), |col| {
                    col.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(match locale {
                                        Locale::ZhCn => {
                                            format!("工具 ({})", gw.declared_tools.len())
                                        }
                                        Locale::EnUs => {
                                            format!("Tools ({})", gw.declared_tools.len())
                                        }
                                    }),
                            )
                            .children(gw.declared_tools.iter().map(|t| {
                                v_flex()
                                    .p_2()
                                    .rounded_md()
                                    .bg(palette.bg_canvas)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_family(palette.mono_font_family)
                                            .text_color(palette.text_primary)
                                            .child(t.name.clone()),
                                    )
                                    .when(!t.description.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_secondary)
                                                .child(t.description.clone()),
                                        )
                                    })
                            })),
                    )
                })
                .into_any_element()
        }
        SelectedMcpTarget::Managed(item, _gw_opt) => {
            let item = (**item).clone();
            let probe_state = store
                .capabilities_ui
                .mcp_probe_states
                .get(&item.key)
                .cloned();
            let is_testing = matches!(probe_state, Some(McpProbeState::Testing));

            let sec_key_input = item.scope.map(|_| {
                let inp = window.use_keyed_state(
                    ElementId::Name(
                        format!("mcp-sec-key-{}-{secret_gen}", item.config.name).into(),
                    ),
                    cx,
                    |window, cx| {
                        InputState::new(window, cx).placeholder(
                            if item.config.transport == McpTransportKind::Stdio {
                                "ENV_KEY"
                            } else {
                                "Authorization"
                            },
                        )
                    },
                );
                let inp_sub = inp.clone();
                let st_sub = app_state.clone();
                let _sub = window.use_keyed_state(
                    ElementId::Name(
                        format!("mcp-sec-key-sub-{}-{secret_gen}", item.config.name).into(),
                    ),
                    cx,
                    move |window, cx| {
                        window.subscribe(
                            &inp_sub,
                            cx,
                            move |_, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                                    st_sub.update(cx, |_, cx| cx.notify());
                                }
                            },
                        )
                    },
                );
                inp
            });
            let sec_val_input = item.scope.map(|_| {
                let inp = window.use_keyed_state(
                    ElementId::Name(
                        format!("mcp-sec-val-{}-{secret_gen}", item.config.name).into(),
                    ),
                    cx,
                    |window, cx| {
                        InputState::new(window, cx)
                            .masked(true)
                            .placeholder(tr(
                                locale,
                                "Secret value (stored locally)",
                                "凭据值（仅本机私有存储）",
                            ))
                    },
                );
                let inp_sub = inp.clone();
                let st_sub = app_state.clone();
                let _sub = window.use_keyed_state(
                    ElementId::Name(
                        format!("mcp-sec-val-sub-{}-{secret_gen}", item.config.name).into(),
                    ),
                    cx,
                    move |window, cx| {
                        window.subscribe(
                            &inp_sub,
                            cx,
                            move |_, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                                    st_sub.update(cx, |_, cx| cx.notify());
                                }
                            },
                        )
                    },
                );
                inp
            });

            let is_confirming_del = confirm_delete
                .as_ref()
                .is_some_and(|(sc, nm)| Some(*sc) == item.scope && nm == &item.config.name);

            let st_test = app_state.clone();
            let st_edit = app_state.clone();
            let st_copy_g = app_state.clone();
            let st_copy_p = app_state.clone();
            let st_del_req = app_state.clone();
            let st_del_ok = app_state.clone();
            let st_del_cancel = app_state.clone();
            let st_clear_sec = app_state.clone();

            let key_for_test = item.key.clone();
            let name_for_test = item.config.name.clone();
            let rec_for_edit = item.config.clone();
            let rec_copy_g = item.config.clone();
            let rec_copy_p = item.config.clone();

            crate::ui::controls::round_window_bottom_corners(
                v_flex()
                    .w(inspector_w)
                    .flex_shrink_0()
                    .h_full()
                    .min_h_0()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .bg(palette.bg_surface),
                false,
                true,
                window,
                cx,
            )
            .overflow_y_scrollbar()
            .id("set-mcp-inspector-scroll")
                .p_5()
                .gap_4()
                // Header
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.body)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(item.config.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(palette.bg_canvas)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_secondary)
                                        .child(format!(
                                            "{} · {}",
                                            item.source_label,
                                            friendly_mcp_transport(item.config.transport)
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_family(palette.mono_font_family)
                                .text_color(palette.text_secondary)
                                .child(item.config.endpoint_display()),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_family(palette.mono_font_family)
                                .text_color(palette.text_muted)
                                .child(item.config_path.display().to_string()),
                        ),
                )
                // Primary action bar
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .when_some(item.scope, |row, scope| {
                            row.child(
                                action_button(
                                    "set-mcp-test-conn",
                                    if is_testing {
                                        tr(locale, "Testing…", "探测中…")
                                    } else {
                                        tr(locale, "Test Connection", "测试连接与工具")
                                    },
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(is_testing)
                                .on_click(move |_, _, cx| {
                                    let k = key_for_test.clone();
                                    let n = name_for_test.clone();
                                    st_test.update(cx, |s, cx| {
                                        s.test_mcp_server(k, scope, n, cx);
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "set-mcp-edit-btn",
                                    tr(locale, "Edit", "编辑"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let rec = rec_for_edit.clone();
                                    st_edit.update(cx, |s, cx| {
                                        s.store.open_mcp_edit_modal(scope, &rec);
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .when(item.read_only, |row| {
                            row.child(
                                action_button(
                                    "mcp-copy-global",
                                    tr(locale, "Copy to Global", "导入到全局"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let rec = rec_copy_g.clone();
                                    st_copy_g.update(cx, |s, cx| {
                                        s.copy_external_mcp(rec, CapabilityScope::Global, cx);
                                    });
                                }),
                            )
                            .when(has_workdir, |r| {
                                r.child(
                                    action_button(
                                        "mcp-copy-project",
                                        tr(locale, "Copy to Project", "导入到项目"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let rec = rec_copy_p.clone();
                                        st_copy_p.update(cx, |s, cx| {
                                            s.copy_external_mcp(
                                                rec,
                                                CapabilityScope::Project,
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            })
                        }),
                )
                // Live Probe Results Card (Tools / Resources / Prompts / Diagnostics)
                .when_some(probe_state, |col, st| match st {
                    McpProbeState::Testing => col.child(
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(palette.bg_canvas)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                locale,
                                "Connecting & handshaking with MCP server…",
                                "正在握手连接 MCP 服务器并探测工具列表…",
                            )),
                    ),
                    McpProbeState::Err(msg) => col.child(
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(palette.danger.opacity(0.08))
                            .border_1()
                            .border_color(palette.danger.opacity(0.24))
                            .text_size(palette.fonts.xs)
                            .text_color(palette.danger)
                            .child(msg),
                    ),
                    McpProbeState::Ok(probe) => col.child(
                        v_flex()
                            .w_full()
                            .p_3()
                            .gap_2()
                            .rounded_lg()
                            .bg(palette.bg_canvas)
                            .border_1()
                            .border_color(palette.success.opacity(0.32))
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.success)
                                    .child(match locale {
                                        Locale::ZhCn => format!(
                                            "{} {} · {}ms（{} 个工具 · {} 项资源 · {} 个提示）",
                                            probe.server_name,
                                            probe.server_version,
                                            probe.latency_ms,
                                            probe.tools.len(),
                                            probe.resources.len(),
                                            probe.prompts.len()
                                        ),
                                        Locale::EnUs => format!(
                                            "{} {} · {}ms ({} tools, {} resources, {} prompts)",
                                            probe.server_name,
                                            probe.server_version,
                                            probe.latency_ms,
                                            probe.tools.len(),
                                            probe.resources.len(),
                                            probe.prompts.len()
                                        ),
                                    }),
                            )
                            .children(probe.tools.iter().take(24).map(|t| {
                                v_flex()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_family(palette.mono_font_family)
                                            .text_color(palette.text_primary)
                                            .child(t.name.clone()),
                                    )
                                    .when(!t.description.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_secondary)
                                                .child(t.description.clone()),
                                        )
                                    })
                            })),
                    ),
                })
                // Private 0600 Secrets section (QioQio-managed servers only)
                .when_some(item.scope, |col, scope| {
                    let is_http = item.config.transport != McpTransportKind::Stdio;
                    let srv_name_add = item.config.name.clone();
                    let srv_name_clear = item.config.name.clone();
                    let st_save_sec = app_state.clone();
                    let stored_keys: Vec<String> = item
                        .secrets_summary
                        .env_keys
                        .iter()
                        .map(|k| format!("env:{k}"))
                        .chain(
                            item.secrets_summary
                                .header_keys
                                .iter()
                                .map(|k| format!("header:{k}")),
                        )
                        .collect();

                    col.child(
                        v_flex()
                            .w_full()
                            .pt_3p5()
                            .gap_2()
                            .map(|s| crate::ui::controls::style_flat_section(s, palette))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(tr(
                                                locale,
                                                "Private Secrets (Local Only)",
                                                "私有凭据（仅本机存储）",
                                            )),
                                    )
                                    .when(!stored_keys.is_empty(), |r| {
                                        r.child(
                                            action_button(
                                                "mcp-secrets-clear",
                                                tr(locale, "Clear All", "全部清空"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let n = srv_name_clear.clone();
                                                st_clear_sec.update(cx, |s, cx| {
                                                    s.clear_mcp_secrets(scope, n, cx);
                                                });
                                            }),
                                        )
                                    }),
                            )
                            .when(stored_keys.is_empty(), |c| {
                                c.child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "No secrets stored yet. Values stay in private local storage and are never written to project .mcp.json.",
                                            "暂未保存私有凭据。凭据值仅保存在本机私有存储，绝不写入项目 .mcp.json。",
                                        )),
                                )
                            })
                            .when(!stored_keys.is_empty(), |c| {
                                c.child(
                                    h_flex().flex_wrap().gap_1p5().children(
                                        stored_keys.iter().map(|k| {
                                            div()
                                                .px_2()
                                                .py(px(1.5))
                                                .rounded_sm()
                                                .bg(palette.bg_canvas)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_secondary)
                                                .child(k.clone())
                                        }),
                                    ),
                                )
                            })
                            .when_some(
                                sec_key_input.zip(sec_val_input),
                                |c, (k_in, v_in)| {
                                    let can_save_sec = !k_in.read(cx).value().trim().is_empty()
                                        && !v_in.read(cx).value().trim().is_empty();
                                    let k_read = k_in.clone();
                                    let v_read = v_in.clone();
                                    c.child(
                                        v_flex()
                                            .gap_1p5()
                                            .child(with_input_edit_context_menu(
                                                Input::new(&k_in).small(),
                                                &k_in,
                                                app_state,
                                            ))
                                            .child(with_input_edit_context_menu(
                                                Input::new(&v_in).small(),
                                                &v_in,
                                                app_state,
                                            ))
                                            .child(
                                                action_button(
                                                    "mcp-secret-save",
                                                    if is_http {
                                                        tr(
                                                            locale,
                                                            "Save Header Secret",
                                                            "保存 Header 凭据",
                                                        )
                                                    } else {
                                                        tr(
                                                            locale,
                                                            "Save Env Secret",
                                                            "保存环境变量凭据",
                                                        )
                                                    },
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .disabled(!can_save_sec)
                                                .on_click(move |_, _, cx| {
                                                    let k = k_read.read(cx).value().to_string();
                                                    let v = v_read.read(cx).value().to_string();
                                                    let n = srv_name_add.clone();
                                                    st_save_sec.update(cx, |s, cx| {
                                                        s.add_mcp_secret_kv(
                                                            scope, n, is_http, k, v, cx,
                                                        );
                                                    });
                                                }),
                                            ),
                                    )
                                },
                            ),
                    )
                })
                // Opt-in ACP Target Agents passthrough section
                .when_some(item.scope, |col, scope| {
                    col.child(
                        v_flex()
                            .w_full()
                            .pt_3p5()
                            .gap_2()
                            .map(|s| crate::ui::controls::style_flat_section(s, palette))
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(tr(
                                        locale,
                                        "ACP Session Passthrough (Opt-in)",
                                        "ACP 会话按需透传（不改写外部配置）",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Native QioQio threads always load enabled servers. Check external ACP agents below to forward via session/new mcpServers.",
                                        "Native 会话默认加载已启用服务器；勾选以下外部 ACP Agent 后将通过 session/new 协议按需透传。",
                                    )),
                            )
                            .child(
                                h_flex().flex_wrap().gap_3().children(
                                    ACP_TARGET_AGENT_OPTIONS.iter().map(|(id, label)| {
                                        let checked = item
                                            .config
                                            .target_agents
                                            .iter()
                                            .any(|a| a == id || a == "*");
                                        let aid = (*id).to_owned();
                                        let srv_name = item.config.name.clone();
                                        let st_ag = app_state.clone();
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Checkbox::new(ElementId::Name(
                                                    format!(
                                                        "mcp-acp-agent-{}-{}",
                                                        item.config.name, id
                                                    )
                                                    .into(),
                                                ))
                                                .checked(checked)
                                                .on_click(move |_, _, cx| {
                                                    let a = aid.clone();
                                                    let n = srv_name.clone();
                                                    st_ag.update(cx, |s, cx| {
                                                        s.toggle_mcp_target_agent(scope, n, a, cx);
                                                    });
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_secondary)
                                                    .child(*label),
                                            )
                                    }),
                                ),
                            ),
                    )
                })
                // Delete section (QioQio-owned servers only)
                .when_some(item.scope, |col, scope| {
                    let name_del = item.config.name.clone();
                    col.child(
                        v_flex()
                            .w_full()
                            .pt_2()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .gap_2()
                            .when(!is_confirming_del, |c| {
                                c.child(
                                    action_button(
                                        "mcp-delete-btn",
                                        tr(locale, "Delete MCP Server", "删除 MCP 服务器"),
                                        ControlTone::Danger,
                                        ControlSize::Compact,
                                        &pal,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let n = name_del.clone();
                                        st_del_req.update(cx, |s, cx| {
                                            s.store.capabilities_ui.confirm_delete_mcp =
                                                Some((scope, n));
                                            cx.notify();
                                        });
                                    }),
                                )
                            })
                            .when(is_confirming_del, |c| {
                                let del_srv_name = item.config.name.clone();
                                c.child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.danger)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "确定删除 MCP 服务器「{del_srv_name}」及其本机私有凭据？"
                                            ),
                                            Locale::EnUs => format!(
                                                "Remove MCP server “{del_srv_name}” and its stored local secrets?"
                                            ),
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            action_button(
                                                "mcp-delete-confirm",
                                                tr(locale, "Confirm Delete", "确认删除"),
                                                ControlTone::Danger,
                                                ControlSize::Compact,
                                                &pal,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_del_ok.update(cx, |s, cx| {
                                                    s.confirm_delete_mcp(cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                "mcp-delete-cancel",
                                                tr(locale, "Cancel", "取消"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                &pal,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_del_cancel.update(cx, |s, cx| {
                                                    s.store.capabilities_ui.confirm_delete_mcp =
                                                        None;
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                            }),
                    )
                })
                .into_any_element()
        }
    }
}
