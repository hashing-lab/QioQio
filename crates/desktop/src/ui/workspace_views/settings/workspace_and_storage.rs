use super::super::*;

pub(super) fn render_settings_git_worktrees_tab(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let projects_snapshot = store.projects.clone();
    let threads_snapshot = store.threads.clone();

    let st_adaptive = app_state.clone();
    v_flex()
        .gap_5()
        .child(flat_section_heading(
            tr(locale, "Workspace & Git", "工作区与 Git"),
            Some(tr(
                locale,
                "Defaults used when creating new threads, isolated Git worktrees, and M6 adaptive Harness routing.",
                "新建对话、创建隔离 Git worktree 与启用 M6 自适应 Harness 路由时的默认配置。",
            )),
            palette,
        ))
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(flat_info_row(
                    tr(locale, "Default model", "默认模型"),
                    &cfg.default_model_id,
                    palette,
                ))
                .child(flat_info_row(
                    tr(
                        locale,
                        "Default reasoning effort",
                        "默认推理深度",
                    ),
                    cfg.default_reasoning_effort.label_for(locale),
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Default work mode", "默认执行模式"),
                    cfg.default_work_mode.label_for(locale),
                    palette,
                ))
                .child(flat_info_row(
                    tr(
                        locale,
                        "Worktree branch prefix",
                        "Worktree 分支前缀",
                    ),
                    &cfg.worktree_prefix,
                    palette,
                ))
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Adaptive Harness routing (M6)",
                        "自适应 Harness 路由 (M6)",
                    ),
                    tr(
                        locale,
                        "Defers heavy hook plugins on lightweight read-only prompts while keeping security guards and KV-cache prefixes intact.",
                        "在轻量只读提示词下延后加载重型钩子插件，同时完整保留安全校验与 KV 缓存前缀。",
                    ),
                    "set-adaptive-routing",
                    cfg.adaptive_plugin_routing,
                    palette,
                    move |val, cx| {
                        st_adaptive.update(cx, |s, cx| {
                            s.store.set_adaptive_plugin_routing(val);
                            cx.notify();
                        });
                    },
                )),
        )
        .child({
            let st_proj_add = app_state.clone();
            let can_remove_any = projects_snapshot.len() > 1;
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(flat_section_heading(
                            tr(locale, "Workspace Projects", "工作区项目"),
                            Some(tr(
                                locale,
                                "Projects shown in the sidebar project filter and thread creation menu.",
                                "用于侧边栏项目筛选器与新建对话的工作区目录。",
                            )),
                            palette,
                        ))
                        .child(
                            action_button(
                                "set-proj-add",
                                t(locale, UiText::SidebarAddProject),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FolderPlus))
                            .on_click(move |_, _, cx| {
                                    st_proj_add.update(cx, |s, cx| {
                                        s.store.command_palette_open = true;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    settings_group_card(palette).children(
                        projects_snapshot.iter().enumerate().map(|(idx, proj)| {
                            let pid = proj.id.clone();
                            let thread_count = threads_snapshot
                                .iter()
                                .filter(|t| t.project_id == proj.id)
                                .count();
                            let is_last = idx + 1 == projects_snapshot.len();
                            let st_rm = app_state.clone();
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .gap_3()
                                .items_center()
                                .when(!is_last, |r| {
                                    r.border_b_1().border_color(palette.border_subtle)
                                })
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(15.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(13.5))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(proj.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{} · {} {}",
                                                    proj.root_path,
                                                    thread_count,
                                                    tr(locale, "threads", "个对话")
                                                )),
                                        ),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-proj-rm-{}", proj.id).into(),
                                        ),
                                        tr(locale, "Remove", "移除"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(!can_remove_any)
                                    .on_click(move |_, _, cx| {
                                        let id_rm = pid.clone();
                                        st_rm.update(cx, |s, cx| {
                                            if let Err(err) = s.store.remove_project(&id_rm) {
                                                s.store.push_toast(
                                                    ToastLevel::Warning,
                                                    err,
                                                    None,
                                                );
                                            }
                                            cx.notify();
                                        });
                                    }),
                                )
                        }),
                    ),
                )
        })
        .into_any_element()

}

pub(super) fn render_settings_storage_toml_tab(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let diag_checks = store.live_diagnostics_checks.clone();
    let diag_running = store.live_diagnostics_running;
    let diag_err = store.live_diagnostics_error.clone();
    let config_path_str = store.config_path.display().to_string();
    let db_label = store.db.path_label();
    let st_dev_tools = app_state.clone();
    let st_diag = app_state.clone();

    v_flex()
        .gap_6()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(flat_section_heading(
                    tr(
                        locale,
                        "Diagnostics & Advanced",
                        "诊断与高级设置",
                    ),
                    Some(tr(
                        locale,
                        "Live self-checks, internal service endpoints, local storage paths, and developer tools.",
                        "实时系统自检、内部服务端点、本地存储路径与开发者调试工具。",
                    )),
                    palette,
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child({
                            let st_doc = app_state.clone();
                            action_button(
                                "set-diag-doctor",
                                tr(
                                    locale,
                                    "Run Harness Doctor",
                                    "运行 Harness 体检",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_doc.update(cx, |s, cx| {
                                    s.run_harness_doctor(cx);
                                });
                            })
                        })
                        .child(
                            action_button(
                                "set-diag-run",
                                if diag_running {
                                    tr(locale, "Running…", "检测中…")
                                } else {
                                    tr(
                                        locale,
                                        "Run Gateway Checks",
                                        "运行网关检查",
                                    )
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_diag.update(cx, |s, cx| {
                                        s.run_gateway_diagnostics(cx);
                                    });
                                }),
                        ),
                ),
        )
        .when_some(store.live_harness_doctor_error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(palette.fs(12.0))
                    .text_color(palette.danger)
                    .child(err),
            )
        })
        .when_some(store.live_harness_doctor.clone(), |col, doc| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(flat_info_row(
                        tr(locale, "Auth Authority", "认证授权源"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}（{} 个网关供应商）",
                                doc.auth_authority, doc.registered_providers
                            ),
                            Locale::EnUs => format!(
                                "{} ({} gateway providers)",
                                doc.auth_authority, doc.registered_providers
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "qioqiod Daemon", "qioqiod 守护进程"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{} · {} 个托管会话",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                            Locale::EnUs => format!(
                                "{} · {} hosted sessions",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "ACP Adapters", "ACP 适配器"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}/{} 已就绪 ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                            Locale::EnUs => format!(
                                "{}/{} on PATH ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                        },
                        palette,
                    )),
            )
        })
        .child({
            let events = store.active_thread_session_events();
            v_flex()
                .when(!events.is_empty(), |col| {
                    col.gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "当前对话事件树（{} 条事件）",
                                        events.len()
                                    ),
                                    Locale::EnUs => format!(
                                        "Active Thread Event Tree ({} events)",
                                        events.len()
                                    ),
                                }),
                        )
                        .children(events.into_iter().rev().take(6).map(|ev| {
                            let eid = ev.event_id.clone();
                            let st_rw = app_state.clone();
                            h_flex()
                                .py_1()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(format!(
                                            "[{}] {}",
                                            ev.kind, ev.preview
                                        )),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("ev-rewind-{}", ev.event_id).into(),
                                        ),
                                        tr(
                                            locale,
                                            "Rewind here",
                                            "回退至此",
                                        ),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let target = eid.clone();
                                        st_rw.update(cx, |s, cx| {
                                            s.store.rewind_active_thread_to_event(&target);
                                            cx.notify();
                                        });
                                    }),
                                )
                        }))
                })
        })
        .children(diag_err.map(|err| {
            div()
                .text_size(palette.fs(12.0))
                .text_color(palette.danger)
                .child(err)
        }))
        .when(!diag_checks.is_empty(), |col| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .children(diag_checks.into_iter().map(|chk| {
                        h_flex()
                            .py_2p5()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.0))
                                            .text_color(palette.text_primary)
                                            .child(chk.title),
                                    )
                                    .when_some(chk.detail, |c, d| {
                                        c.child(
                                            div()
                                                .text_size(palette.fs(11.5))
                                                .text_color(palette.text_muted)
                                                .child(d),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(if chk.ok {
                                        palette.success
                                    } else {
                                        palette.warning
                                    })
                                    .child(if chk.ok {
                                        tr(locale, "OK", "正常")
                                    } else {
                                        tr(locale, "Check", "需检查")
                                    }),
                            )
                    })),
            )
        })
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(flat_info_row(
                    tr(locale, "Service internals", "服务内部状态"),
                    &match &live_status {
                        Some(st) => match locale {
                            Locale::ZhCn => format!(
                                "阶段: {:?} · 网关 :{} · 前端 :{} · 代理: {:?}",
                                st.phase,
                                st.gateway.port,
                                st.frontend.port,
                                st.system_proxy.state
                            ),
                            Locale::EnUs => format!(
                                "Phase: {:?} · Gateway :{} · Frontend :{} · Proxy: {:?}",
                                st.phase,
                                st.gateway.port,
                                st.frontend.port,
                                st.system_proxy.state
                            ),
                        },
                        None => tr(locale, "Disconnected", "未连接")
                            .to_owned(),
                    },
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Preferences TOML", "TOML 配置文件"),
                    &config_path_str,
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Local SQLite WAL", "本地 SQLite WAL"),
                    db_label,
                    palette,
                ))
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Show Developer Panel controls",
                        "显示开发者面板入口",
                    ),
                    tr(
                        locale,
                        "Expose mock transport and preset inspector buttons in Workspace chrome (Ctrl+Shift+D).",
                        "在工作区界面中展示模拟传输与预设调试工具（快捷键 Ctrl+Shift+D）。",
                    ),
                    "set-view-devtools",
                    cfg.show_developer_tools,
                    palette,
                    move |v, cx| {
                        st_dev_tools.update(cx, |s, cx| {
                            s.store.set_show_developer_tools(v);
                            cx.notify();
                        });
                    },
                ))
                .child({
                    let st_reset = app_state.clone();
                    h_flex()
                        .py_3p5()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "TOML Preferences",
                                    "TOML 偏好配置",
                                )),
                        )
                        .child(
                            action_button(
                                "set-reset-config-btn",
                                t(locale, UiText::SettingsResetConfig),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_reset.update(cx, |s, cx| {
                                        s.store.delete_confirm_modal =
                                            Some(DeleteConfirmTarget::ResetConfig);
                                        cx.notify();
                                    });
                                }),
                        )
                }),
        )
        .into_any_element()

}
