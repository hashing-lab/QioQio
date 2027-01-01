//! Multi-tab `+ Add / Edit / Import MCP` modal dialog (Structured Form + JSON / `.mcp.json` import)
//! with `stdio` / `streamable_http` / `sse` support, `0600` secret separation, candidate preview,
//! and conflict resolution.

use gpui_kit::FontWeight;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use qioqio_profiles::capabilities::{CapabilityScope, ConflictPolicy, McpTransportKind};

use super::friendly_mcp_transport;
use super::super::super::*;
use crate::state::{ACP_TARGET_AGENT_OPTIONS, McpAddModalState, McpAddTab};
use crate::ui::controls::{style_dialog_panel, style_surface_card};
use crate::ui::motion;

pub fn render_mcp_add_modal(
    app_state: &Entity<AppState>,
    draft: &McpAddModalState,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let pal = *palette;
    let locale = app_state.read(cx).store.active_locale();
    let has_workdir = app_state.read(cx).store.active_workdir().is_some();
    let is_editing = draft.editing_original_name.is_some();
    let key_prefix = format!("mcp-add-{}", draft.session_gen);

    let init_name = draft.name.clone();
    let init_cmd = draft.command.clone();
    let init_args = draft.args_line.clone();
    let init_cwd = draft.cwd.clone();
    let init_url = draft.url.clone();
    let init_prefix = draft.tool_prefix.clone();
    let init_note = draft.note.clone();

    let name_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-name").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder("github");
            s.set_value(init_name, window, cx);
            s
        },
    );
    let cmd_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-cmd").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder("npx");
            s.set_value(init_cmd, window, cx);
            s
        },
    );
    let args_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-args").into()),
        cx,
        |window, cx| {
            let mut s =
                InputState::new(window, cx).placeholder("-y @modelcontextprotocol/server-github");
            s.set_value(init_args, window, cx);
            s
        },
    );
    let cwd_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-cwd").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr(locale, "Optional working directory", "可选工作目录"));
            s.set_value(init_cwd, window, cx);
            s
        },
    );
    let url_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-url").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder("https://mcp.example.com/v1");
            s.set_value(init_url, window, cx);
            s
        },
    );
    let prefix_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-prefix").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Optional tool prefix (e.g. gh_)",
                "可选工具前缀（如 gh_）",
            ));
            s.set_value(init_prefix, window, cx);
            s
        },
    );
    let note_in = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-note").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr(locale, "Optional description/note", "可选备注"));
            s.set_value(init_note, window, cx);
            s
        },
    );
    let env_ta = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-env").into()),
        cx,
        |window, cx| {
            TextareaState::new(window, cx)
                .placeholder("GITHUB_TOKEN=ghp_...\nAPI_BASE=https://...")
                .rows(3)
        },
    );
    let headers_ta = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-headers").into()),
        cx,
        |window, cx| {
            TextareaState::new(window, cx)
                .placeholder("Authorization: Bearer ...\nX-Tenant: ...")
                .rows(3)
        },
    );
    let json_ta = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-json").into()),
        cx,
        |window, cx| {
            TextareaState::new(window, cx)
                .placeholder(
                    "{\n  \"mcpServers\": {\n    \"github\": { \"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-github\"] }\n  }\n}",
                )
                .rows(8)
        },
    );

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_tab = app_state.clone();
    let st_scope = app_state.clone();
    let st_transport = app_state.clone();
    let st_conflict = app_state.clone();
    let st_deferred = app_state.clone();

    let tab_idx = match draft.tab {
        McpAddTab::Form => 0,
        McpAddTab::JsonImport => 1,
    };
    let tab_bar = (!is_editing).then(|| {
        segmented_control(
            "mcp-add-tabs",
            vec![
                SegmentedOption {
                    id: "mcp-add-tab-form".into(),
                    label: tr(locale, "Structured Form", "结构化表单").into(),
                    icon: None,
                },
                SegmentedOption {
                    id: "mcp-add-tab-json".into(),
                    label: tr(locale, "JSON / .mcp.json", "粘贴 JSON / 导入文件").into(),
                    icon: None,
                },
            ],
            tab_idx,
            ControlSize::Compact,
            palette,
            move |idx, _, cx| {
                let tab = if idx == 1 {
                    McpAddTab::JsonImport
                } else {
                    McpAddTab::Form
                };
                st_tab.update(cx, |s, cx| {
                    if let Some(m) = s.store.capabilities_ui.mcp_add_modal.as_mut() {
                        m.tab = tab;
                        m.error = None;
                    }
                    cx.notify();
                });
            },
        )
    });

    let scope_idx = match draft.scope {
        CapabilityScope::Global => 0,
        CapabilityScope::Project => 1,
    };
    let edit_scope_tip: Option<gpui_kit::SharedString> = is_editing.then(|| {
        tr(
            locale,
            "Scope cannot be changed while editing an existing server",
            "编辑现有服务器时不可更改写入位置",
        )
        .into()
    });
    let no_wd_tip: Option<gpui_kit::SharedString> = (!has_workdir).then(|| {
        tr(
            locale,
            "Open a local project workspace to save to Project (.mcp.json)",
            "请先打开本地项目工作区再写入当前项目 (.mcp.json)",
        )
        .into()
    });
    let scope_control = segmented_control_with_disabled(
        "mcp-add-scope",
        vec![
            DisabledSegmentedOption {
                id: "mcp-add-scope-global".into(),
                label: tr(locale, "Global Config", "全局配置").into(),
                disabled: is_editing,
                tooltip: edit_scope_tip.clone(),
            },
            DisabledSegmentedOption {
                id: "mcp-add-scope-project".into(),
                label: tr(locale, "Project (.mcp.json)", "当前项目 (.mcp.json)").into(),
                disabled: is_editing || !has_workdir,
                tooltip: edit_scope_tip.or(no_wd_tip),
            },
        ],
        scope_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            if is_editing {
                return;
            }
            let sc = if idx == 1 {
                CapabilityScope::Project
            } else {
                CapabilityScope::Global
            };
            if sc == CapabilityScope::Project && !has_workdir {
                return;
            }
            st_scope.update(cx, |s, cx| {
                let existing_names: std::collections::HashSet<String> = s
                    .store
                    .capabilities_ui
                    .mcp_catalog
                    .servers
                    .iter()
                    .filter(|srv| srv.scope == Some(sc))
                    .map(|srv| srv.config.name.clone())
                    .collect();
                if let Some(m) = s.store.capabilities_ui.mcp_add_modal.as_mut() {
                    m.scope = sc;
                    for cand in &mut m.json_candidates {
                        cand.already_exists = existing_names.contains(&cand.record.name);
                    }
                }
                cx.notify();
            });
        },
    );

    let transport_idx = match draft.transport {
        McpTransportKind::Stdio => 0,
        McpTransportKind::StreamableHttp => 1,
        McpTransportKind::Sse => 2,
    };
    let transport_control = segmented_control(
        "mcp-add-transport",
        vec![
            SegmentedOption {
                id: "mcp-add-tr-stdio".into(),
                label: "stdio".into(),
                icon: None,
            },
            SegmentedOption {
                id: "mcp-add-tr-http".into(),
                label: "Streamable HTTP".into(),
                icon: None,
            },
            SegmentedOption {
                id: "mcp-add-tr-sse".into(),
                label: "SSE".into(),
                icon: None,
            },
        ],
        transport_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            let trp = match idx {
                1 => McpTransportKind::StreamableHttp,
                2 => McpTransportKind::Sse,
                _ => McpTransportKind::Stdio,
            };
            st_transport.update(cx, |s, cx| {
                if let Some(m) = s.store.capabilities_ui.mcp_add_modal.as_mut() {
                    m.transport = trp;
                    m.error = None;
                }
                cx.notify();
            });
        },
    );

    let conflict_idx = match draft.conflict {
        ConflictPolicy::Skip => 0,
        ConflictPolicy::Overwrite => 1,
        ConflictPolicy::Rename => 2,
    };
    let conflict_control = segmented_control(
        "mcp-add-conflict",
        vec![
            SegmentedOption {
                id: "mcp-add-conflict-skip".into(),
                label: tr(locale, "Skip existing", "同名跳过").into(),
                icon: None,
            },
            SegmentedOption {
                id: "mcp-add-conflict-overwrite".into(),
                label: tr(locale, "Overwrite", "覆盖同名").into(),
                icon: None,
            },
            SegmentedOption {
                id: "mcp-add-conflict-rename".into(),
                label: tr(locale, "Auto-rename", "自动重命名").into(),
                icon: None,
            },
        ],
        conflict_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            let pol = match idx {
                1 => ConflictPolicy::Overwrite,
                2 => ConflictPolicy::Rename,
                _ => ConflictPolicy::Skip,
            };
            st_conflict.update(cx, |s, cx| {
                if let Some(m) = s.store.capabilities_ui.mcp_add_modal.as_mut() {
                    m.conflict = pol;
                }
                cx.notify();
            });
        },
    );

    let selected_count = draft.selected_names.len();
    let can_submit = match draft.tab {
        McpAddTab::Form => true,
        McpAddTab::JsonImport => selected_count > 0,
    };

    let st_confirm = app_state.clone();
    let is_form = draft.tab == McpAddTab::Form;
    let name_read = name_in.clone();
    let cmd_read = cmd_in.clone();
    let args_read = args_in.clone();
    let cwd_read = cwd_in.clone();
    let url_read = url_in.clone();
    let prefix_read = prefix_in.clone();
    let note_read = note_in.clone();
    let env_read = env_ta.clone();
    let headers_read = headers_ta.clone();

    let has_advanced_values = !draft.cwd.trim().is_empty()
        || !draft.tool_prefix.trim().is_empty()
        || !draft.note.trim().is_empty()
        || draft.deferred
        || !draft.target_agents.is_empty();
    let adv_open_state = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-adv-open").into()),
        cx,
        |_, _| has_advanced_values,
    );
    let adv_open = *adv_open_state.read(cx);
    let adv_open_toggle = adv_open_state.clone();

    let max_body_h = (f32::from(window.viewport_size().height) - 230.0).clamp(280.0, 580.0);

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("mcp-add-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_mcp_add_modal();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("mcp-add-modal")
                .w(px(660.0))
                .max_w_full()
                .map(|p| style_dialog_panel(p, &pal))
                .on_click(|_, _, cx| cx.stop_propagation())
                .test_support()
                // Header
                .child(
                    h_flex()
                        .px_5()
                        .py_3p5()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fonts.body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(if is_editing {
                                    tr(locale, "Edit MCP Server", "编辑 MCP 服务器")
                                } else {
                                    tr(locale, "Add MCP Server", "添加 MCP 服务器")
                                }),
                        )
                        .child(
                            icon_button(
                                "mcp-add-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.close_mcp_add_modal();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Body
                .child(
                    v_flex()
                        .id("mcp-add-body-scroll")
                        .max_h(px(max_body_h))
                        .overflow_y_scrollbar()
                        .px_5()
                        .py_4()
                        .gap_3p5()
                        .when_some(tab_bar, |col, bar| {
                            col.child(h_flex().items_center().child(bar))
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(tr(locale, "Save to", "写入位置")),
                                )
                                .child(scope_control),
                        )
                        .child(match draft.tab {
                            McpAddTab::Form => v_flex()
                                .w_full()
                                .gap_3()
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_3()
                                        .items_end()
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_secondary)
                                                        .child(tr(locale, "Server Name *", "服务器名称 *")),
                                                )
                                                .child(with_input_edit_context_menu(
                                                    Input::new(&name_in).small(),
                                                    &name_in,
                                                    app_state,
                                                )),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_shrink_0()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_secondary)
                                                        .child(tr(locale, "Transport", "传输协议")),
                                                )
                                                .child(transport_control),
                                        ),
                                )
                                .when(draft.transport == McpTransportKind::Stdio, |col| {
                                    col.child(
                                        h_flex()
                                            .w_full()
                                            .gap_3()
                                            .child(
                                                v_flex()
                                                    .w(px(180.0))
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.xs)
                                                            .text_color(palette.text_secondary)
                                                            .child(tr(locale, "Command *", "命令 *")),
                                                    )
                                                    .child(with_input_edit_context_menu(
                                                        Input::new(&cmd_in).small(),
                                                        &cmd_in,
                                                        app_state,
                                                    )),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.xs)
                                                            .text_color(palette.text_secondary)
                                                            .child(tr(locale, "Arguments", "参数（空格分隔）")),
                                                    )
                                                    .child(with_input_edit_context_menu(
                                                        Input::new(&args_in).small(),
                                                        &args_in,
                                                        app_state,
                                                    )),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(
                                                        locale,
                                                        "Env Secrets (KEY=VALUE per line, stored locally only)",
                                                        "环境变量与凭据（每行 KEY=VALUE，仅存于本机私有存储）",
                                                    )),
                                            )
                                            .when(
                                                is_editing && !draft.existing_env_keys.is_empty(),
                                                |c| {
                                                    let keys = draft.existing_env_keys.join(", ");
                                                    c.child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(palette.text_muted)
                                                            .child(match locale {
                                                                Locale::ZhCn => format!(
                                                                    "已保存键：{keys}（留空将自动保留，仅填写需新增或更新的项）"
                                                                ),
                                                                Locale::EnUs => format!(
                                                                    "Existing keys kept if left blank: {keys}"
                                                                ),
                                                            }),
                                                    )
                                                },
                                            )
                                            .child(Textarea::new(&env_ta).small()),
                                    )
                                })
                                .when(draft.transport != McpTransportKind::Stdio, |col| {
                                    col.child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(locale, "Endpoint URL *", "服务 URL *")),
                                            )
                                            .child(with_input_edit_context_menu(
                                                Input::new(&url_in).small(),
                                                &url_in,
                                                app_state,
                                            )),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(
                                                        locale,
                                                        "HTTP Headers (Header: Value per line, stored locally only)",
                                                        "HTTP Headers（每行 Header: Value，仅存于本机私有存储）",
                                                    )),
                                            )
                                            .when(
                                                is_editing && !draft.existing_header_keys.is_empty(),
                                                |c| {
                                                    let keys = draft.existing_header_keys.join(", ");
                                                    c.child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(palette.text_muted)
                                                            .child(match locale {
                                                                Locale::ZhCn => format!(
                                                                    "已保存键：{keys}（留空将自动保留，仅填写需新增或更新的项）"
                                                                ),
                                                                Locale::EnUs => format!(
                                                                    "Existing keys kept if left blank: {keys}"
                                                                ),
                                                            }),
                                                    )
                                                },
                                            )
                                            .child(Textarea::new(&headers_ta).small()),
                                    )
                                })
                                // Collapsible Advanced options (cwd, toolPrefix, note, deferred, ACP passthrough)
                                .child(
                                    v_flex()
                                        .w_full()
                                        .pt_2()
                                        .gap_2p5()
                                        .map(|s| crate::ui::controls::style_flat_section(s, palette))
                                        .child(
                                            action_button(
                                                "mcp-add-adv-toggle",
                                                tr(
                                                    locale,
                                                    "Advanced Options",
                                                    "高级选项（工作目录 / 前缀 / 延迟加载 / ACP 透传）",
                                                ),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .icon(Icon::new(if adv_open {
                                                LucideIcon::ChevronDown
                                            } else {
                                                LucideIcon::ChevronRight
                                            }))
                                            .on_click(move |_, _, cx| {
                                                adv_open_toggle.update(cx, |open, cx| {
                                                    *open = !*open;
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                        .when(adv_open, |adv| {
                                            adv.when(draft.transport == McpTransportKind::Stdio, |c| {
                                                c.child(
                                                    v_flex()
                                                        .gap_1()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(palette.text_secondary)
                                                                .child(tr(locale, "Working Directory", "工作目录（可选）")),
                                                        )
                                                        .child(with_input_edit_context_menu(
                                                            Input::new(&cwd_in).small(),
                                                            &cwd_in,
                                                            app_state,
                                                        )),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_3()
                                                    .items_end()
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fonts.xs)
                                                                    .text_color(palette.text_secondary)
                                                                    .child(tr(locale, "Tool Prefix", "工具名前缀（可选）")),
                                                            )
                                                            .child(with_input_edit_context_menu(
                                                                Input::new(&prefix_in).small(),
                                                                &prefix_in,
                                                                app_state,
                                                            )),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fonts.xs)
                                                                    .text_color(palette.text_secondary)
                                                                    .child(tr(locale, "Note", "备注")),
                                                            )
                                                            .child(with_input_edit_context_menu(
                                                                Input::new(&note_in).small(),
                                                                &note_in,
                                                                app_state,
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.xs)
                                                            .text_color(palette.text_secondary)
                                                            .child(tr(
                                                                locale,
                                                                "Defer tool schemas (discover on demand via tool_search)",
                                                                "延迟加载工具 Schema（按需发现以节省上下文）",
                                                            )),
                                                    )
                                                    .child(
                                                        Switch::new("mcp-add-deferred")
                                                            .checked(draft.deferred)
                                                            .small()
                                                            .on_click(move |checked, _, cx| {
                                                                st_deferred.update(cx, |s, cx| {
                                                                    if let Some(m) = s
                                                                        .store
                                                                        .capabilities_ui
                                                                        .mcp_add_modal
                                                                        .as_mut()
                                                                    {
                                                                        m.deferred = *checked;
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.xs)
                                                            .text_color(palette.text_secondary)
                                                            .child(tr(
                                                                locale,
                                                                "Also forward to ACP agents (session/new mcpServers)",
                                                                "同时透传给外部 ACP Agent（仅通过协议透传，不改写外部配置）",
                                                            )),
                                                    )
                                                    .child(h_flex().flex_wrap().gap_3().children(
                                                        ACP_TARGET_AGENT_OPTIONS.iter().map(|(id, label)| {
                                                            let checked = draft
                                                                .target_agents
                                                                .iter()
                                                                .any(|a| a == id || a == "*");
                                                            let aid = (*id).to_owned();
                                                            let st_ag = app_state.clone();
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(
                                                                    Checkbox::new(ElementId::Name(
                                                                        format!("mcp-add-agent-{id}").into(),
                                                                    ))
                                                                    .checked(checked)
                                                                    .on_click(move |_, _, cx| {
                                                                        let a = aid.clone();
                                                                        st_ag.update(cx, |s, cx| {
                                                                            if let Some(m) = s
                                                                                .store
                                                                                .capabilities_ui
                                                                                .mcp_add_modal
                                                                                .as_mut()
                                                                            {
                                                                                if let Some(pos) = m
                                                                                    .target_agents
                                                                                    .iter()
                                                                                    .position(|x| x == &a)
                                                                                {
                                                                                    m.target_agents.remove(pos);
                                                                                } else {
                                                                                    m.target_agents.push(a);
                                                                                }
                                                                            }
                                                                            cx.notify();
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
                                                    )),
                                            )
                                        }),
                                )
                                .into_any_element(),
                            McpAddTab::JsonImport => {
                                let st_pick = app_state.clone();
                                let st_parse = app_state.clone();
                                let json_for_pick = json_ta.clone();
                                let json_for_parse = json_ta.clone();
                                v_flex()
                                    .w_full()
                                    .gap_2p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "mcp-json-pick-file",
                                                            tr(
                                                                locale,
                                                                "Choose .mcp.json…",
                                                                "选择 .mcp.json 文件…",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            let rx = cx.prompt_for_paths(
                                                                gpui_kit::PathPromptOptions {
                                                                    files: true,
                                                                    directories: false,
                                                                    multiple: false,
                                                                    prompt: Some(
                                                                        tr(
                                                                            locale,
                                                                            "Select .mcp.json file",
                                                                            "选择 .mcp.json 配置文件",
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                },
                                                            );
                                                            let st = st_pick.clone();
                                                            let ta = json_for_pick.clone();
                                                            window
                                                                .spawn(cx, async move |cx| {
                                                                    if let Ok(Ok(Some(paths))) =
                                                                        rx.await
                                                                        && let Some(file) =
                                                                            paths.into_iter().next()
                                                                        && let Ok(text) =
                                                                            std::fs::read_to_string(
                                                                                &file,
                                                                            )
                                                                    {
                                                                        let _ = cx.update(
                                                                            |window, cx| {
                                                                                ta.update(
                                                                                    cx,
                                                                                    |i, cx| {
                                                                                        i.set_value(
                                                                                            text.clone(),
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                                st.update(
                                                                                    cx,
                                                                                    |s, cx| {
                                                                                        s.store
                                                                                            .preview_mcp_json_text(
                                                                                                &text,
                                                                                            );
                                                                                        cx.notify();
                                                                                    },
                                                                                );
                                                                            },
                                                                        );
                                                                    }
                                                                })
                                                                .detach();
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "mcp-json-parse",
                                                            tr(
                                                                locale,
                                                                "Parse & Preview",
                                                                "解析并预览",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let txt = json_for_parse
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            st_parse.update(cx, |s, cx| {
                                                                s.store.preview_mcp_json_text(&txt);
                                                                cx.notify();
                                                            });
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(palette.text_muted)
                                                            .child(tr(locale, "On conflict:", "同名时")),
                                                    )
                                                    .child(conflict_control),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(tr(
                                                        locale,
                                                        "Paste MCP JSON below (placeholder shows format example only), then click Parse & Preview.",
                                                        "在下方粘贴 MCP JSON 配置（框内淡色内容仅为格式示例），然后点击「解析并预览」。",
                                                    )),
                                            )
                                            .child(Textarea::new(&json_ta).small()),
                                    )
                                    .when(!draft.json_candidates.is_empty(), |col| {
                                        col.child(
                                            v_flex()
                                                .w_full()
                                                .p_3()
                                                .gap_2()
                                                .map(|c| style_surface_card(c, &pal))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "解析结果（已选 {selected_count} / {}）",
                                                                draft.json_candidates.len()
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Parsed MCP Servers ({selected_count} / {} selected)",
                                                                draft.json_candidates.len()
                                                            ),
                                                        }),
                                                )
                                                .children(draft.json_candidates.iter().map(|c| {
                                                    let checked = draft
                                                        .selected_names
                                                        .contains(&c.record.name);
                                                    let nm = c.record.name.clone();
                                                    let st_chk = app_state.clone();
                                                    let sec_count =
                                                        c.secret_env.len() + c.secret_headers.len();
                                                    h_flex()
                                                        .w_full()
                                                        .py_1p5()
                                                        .gap_2()
                                                        .items_start()
                                                        .border_t_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            Checkbox::new(ElementId::Name(
                                                                format!(
                                                                    "mcp-cand-chk-{}",
                                                                    c.record.name
                                                                )
                                                                .into(),
                                                            ))
                                                            .checked(checked)
                                                            .on_click(move |val, _, cx| {
                                                                let n = nm.clone();
                                                                st_chk.update(cx, |s, cx| {
                                                                    if let Some(m) = s
                                                                        .store
                                                                        .capabilities_ui
                                                                        .mcp_add_modal
                                                                        .as_mut()
                                                                    {
                                                                        if *val {
                                                                            m.selected_names
                                                                                .insert(n);
                                                                        } else {
                                                                            m.selected_names
                                                                                .remove(&n);
                                                                        }
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            }),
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
                                                                                .text_size(palette.fonts.xs)
                                                                                .font_weight(FontWeight::MEDIUM)
                                                                                .text_color(palette.text_primary)
                                                                                .child(c.record.name.clone()),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_size(palette.fonts.micro)
                                                                                .font_family(palette.mono_font_family)
                                                                                .text_color(palette.text_muted)
                                                                                .child(friendly_mcp_transport(
                                                                                    c.record.transport,
                                                                                )),
                                                                        )
                                                                        .when(sec_count > 0, |r| {
                                                                            r.child(
                                                                                div()
                                                                                    .text_size(palette.fonts.micro)
                                                                                    .text_color(palette.accent)
                                                                                    .child(match locale {
                                                                                        Locale::ZhCn => format!(
                                                                                            "{sec_count} 项凭据隔离存储"
                                                                                        ),
                                                                                        Locale::EnUs => format!(
                                                                                            "{sec_count} secret(s) isolated"
                                                                                        ),
                                                                                    }),
                                                                            )
                                                                        })
                                                                        .when(c.already_exists, |r| {
                                                                            r.child(
                                                                                div()
                                                                                    .px_1p5()
                                                                                    .py(px(1.0))
                                                                                    .rounded_sm()
                                                                                    .bg(palette.warning.opacity(0.16))
                                                                                    .text_size(palette.fonts.micro)
                                                                                    .text_color(palette.warning)
                                                                                    .child(tr(
                                                                                        locale,
                                                                                        "Conflict",
                                                                                        "同名冲突",
                                                                                    )),
                                                                            )
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fonts.micro)
                                                                        .font_family(palette.mono_font_family)
                                                                        .text_color(palette.text_secondary)
                                                                        .child(c.record.endpoint_display()),
                                                                ),
                                                        )
                                                })),
                                        )
                                    })
                                    .into_any_element()
                            }
                        })
                        // Error banner
                        .when_some(draft.error.clone(), |col, err| {
                            col.child(
                                div()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(palette.danger.opacity(0.08))
                                    .border_1()
                                    .border_color(palette.danger.opacity(0.24))
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.danger)
                                    .child(err),
                            )
                        }),
                )
                // Footer
                .child(
                    h_flex()
                        .px_5()
                        .py_3()
                        .justify_end()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            action_button(
                                "mcp-add-cancel",
                                tr(locale, "Cancel", "取消"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.close_mcp_add_modal();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "mcp-add-confirm",
                                if is_form {
                                    tr(locale, "Save MCP Server", "保存 MCP 服务器").to_owned()
                                } else {
                                    match locale {
                                        Locale::ZhCn => format!("导入已选 ({selected_count})"),
                                        Locale::EnUs => {
                                            format!("Import Selected ({selected_count})")
                                        }
                                    }
                                },
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(!can_submit)
                            .on_click(move |_, _, cx| {
                                if is_form {
                                    let name = name_read.read(cx).value().to_string();
                                    let cmd = cmd_read.read(cx).value().to_string();
                                    let args = args_read.read(cx).value().to_string();
                                    let cwd = cwd_read.read(cx).value().to_string();
                                    let url = url_read.read(cx).value().to_string();
                                    let pref = prefix_read.read(cx).value().to_string();
                                    let note = note_read.read(cx).value().to_string();
                                    let env = env_read.read(cx).value().to_string();
                                    let hdrs = headers_read.read(cx).value().to_string();
                                    st_confirm.update(cx, |s, cx| {
                                        s.confirm_mcp_form_modal(
                                            name, cmd, args, cwd, url, pref, note, env, hdrs, cx,
                                        );
                                    });
                                } else {
                                    st_confirm.update(cx, |s, cx| {
                                        s.confirm_mcp_json_import_modal(cx);
                                    });
                                }
                            }),
                        ),
                ),
            "mcp-add-modal-anim",
        ))
}
