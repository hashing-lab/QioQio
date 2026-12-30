use super::super::{details::Details, *};

pub(super) fn render_settings_environment_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();

    let report = store.env_check_report.clone();
    let running = store.env_check_running;
    let busy_id = store.env_fix_busy_id.clone();
    let st_recheck = app_state.clone();
    let st_autofix = app_state.clone();
    let has_auto = report
        .as_ref()
        .is_some_and(crate::infra::env_check::EnvCheckReport::has_safe_auto_fixes);
    let blocking = report.as_ref().map_or(
        0,
        crate::infra::env_check::EnvCheckReport::blocking_count,
    );
    let warnings = report.as_ref().map_or(
        0,
        crate::infra::env_check::EnvCheckReport::warning_count,
    );
    let ready = report.as_ref().map_or(
        0,
        crate::infra::env_check::EnvCheckReport::ready_count,
    );
    let optional_missing = report.as_ref().map_or(
        0,
        crate::infra::env_check::EnvCheckReport::optional_missing_count,
    );
    let checked_at = report
        .as_ref()
        .map(|r| r.checked_at.clone())
        .unwrap_or_else(|| {
            tr(locale, "pending", "待检测").to_owned()
        });

    let banner_color = if report.is_none() {
        palette.text_muted
    } else if blocking > 0 {
        palette.danger
    } else if warnings > 0 {
        palette.warning
    } else {
        palette.success
    };
    let banner_text = if report.is_none() {
        tr(
            locale,
            "Running live environment self-check…",
            "正在执行实时环境自检…",
        )
        .to_owned()
    } else if blocking > 0 {
        match locale {
            Locale::ZhCn => format!(
                "{blocking} 项阻塞 · {warnings} 项需关注 · {ready} 项就绪 · {optional_missing} 项可选未装 · 检测于 {checked_at}"
            ),
            Locale::EnUs => format!(
                "{blocking} blocking · {warnings} attention · {ready} ready · {optional_missing} optional missing · checked {checked_at}"
            ),
        }
    } else if warnings > 0 {
        match locale {
            Locale::ZhCn => format!(
                "0 项阻塞 · {warnings} 项需关注 · {ready} 项就绪 · {optional_missing} 项可选未装 · 检测于 {checked_at}"
            ),
            Locale::EnUs => format!(
                "0 blocking · {warnings} attention · {ready} ready · {optional_missing} optional missing · checked {checked_at}"
            ),
        }
    } else {
        match locale {
            Locale::ZhCn => format!(
                "环境就绪 · {ready} 项就绪 · {optional_missing} 项可选未装 · 检测于 {checked_at}"
            ),
            Locale::EnUs => format!(
                "Environment ready · {ready} ready · {optional_missing} optional missing · checked {checked_at}"
            ),
        }
    };

    v_flex()
        .gap_5()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_4()
                .child(
                    v_flex().flex_1().min_w_0().child(
                        flat_section_heading(
                            tr(locale, "Environment", "环境"),
                            Some(tr(
                                locale,
                                "Checks local runtimes, credentials, and ACP agents.",
                                "检测本地运行时、凭据与 ACP 智能体状态。",
                            )),
                            palette,
                        ),
                    ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_shrink_0()
                        .when(has_auto, |row| {
                            row.child(
                                action_button(
                                    "env-chk-autofix",
                                    tr(
                                        locale,
                                        "Auto-Fix Standard Items",
                                        "自动修复常规项",
                                    ),
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_autofix.update(cx, |s, cx| {
                                        s.run_safe_env_auto_fixes(cx);
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "env-chk-recheck",
                                if running {
                                    tr(
                                        locale,
                                        "Checking…",
                                        "正在检查…",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Re-check All",
                                        "全部重新检查",
                                    )
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_recheck.update(cx, |s, cx| {
                                        s.refresh_env_self_check(cx);
                                    });
                                }),
                        ),
                ),
        )
        // Single flat status strip (zero duplicate KPI grid)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_2p5()
                .gap_2p5()
                .items_center()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(if blocking > 0 {
                    palette.danger.opacity(0.45)
                } else if warnings > 0 {
                    palette.warning.opacity(0.45)
                } else {
                    palette.border_subtle
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(banner_color),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(banner_text),
                ),
        )
        .child(Details::new(
            "set-env-build-details",
            if store
                .runtime_consistency
                .as_ref()
                .is_some_and(crate::infra::version_consistency::RuntimeConsistencyReport::has_mismatch)
            {
                tr(locale, "Component versions differ · Details", "组件版本不一致 · 详情")
            } else {
                tr(locale, "Component build details", "组件构建详情")
            },
            crate::ui::shell::consistency_banner::render_consistency_settings_card(app_state, palette, cx),
            palette,
        ))
        .child(render_research_channels_env_card(app_state, palette, locale, cx))
        // Categorized live check items
        .when_some(report, |col, rep| {
            col.children(EnvCheckCategory::ALL.into_iter().map(|cat| {
                let cat_items: Vec<_> = rep
                    .items
                    .iter()
                    .filter(|i| i.category == cat)
                    .cloned()
                    .collect();
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .pb_1()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(cat.label_for(locale)),
                    )
                    .children(cat_items.into_iter().map(|item| {
                        let display_title = if locale == Locale::ZhCn {
                            match item.title.as_str() {
                                "Model & Agent Credentials" => "模型与智能体凭据".to_owned(),
                                "Model Providers & Keychain" => "模型供应商与密钥库".to_owned(),
                                _ => item.title.clone(),
                            }
                        } else {
                            item.title.clone()
                        };
                        let status_tone = match item.severity {
                            EnvCheckSeverity::Ready => palette.success,
                            EnvCheckSeverity::Blocking => palette.danger,
                            EnvCheckSeverity::Warning => palette.warning,
                            EnvCheckSeverity::OptionalMissing => palette.text_muted,
                        };
                        let sev_label = match item.severity {
                            EnvCheckSeverity::OptionalMissing => {
                                tr(locale, "Not installed (optional)", "未安装（可选）")
                            }
                            EnvCheckSeverity::Warning => tr(locale, "Needs attention", "需关注"),
                            other => other.label_for(locale),
                        };
                        let show_inline_reason = matches!(
                            item.severity,
                            EnvCheckSeverity::Blocking | EnvCheckSeverity::Warning
                        ) && !item.detail.is_empty();
                        let is_busy = busy_id.as_deref()
                            == Some(item.id.as_str());
                        let item_id = item.id.clone();
                        let detail_id = ElementId::Name(format!("env-check-detail-{}", item.id).into());
                        let sev = item.severity;
                        let st_fix = app_state.clone();
                        h_flex()
                            .py_3()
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
                                            .gap_2p5()
                                            .when(cat == EnvCheckCategory::AcpAgents, |row| {
                                                row.child(render_brand_icon(
                                                    BrandIcon::for_provider_or_model(&item.title),
                                                    palette.icon(15.0),
                                                    palette,
                                                ))
                                            })
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(display_title),
                                            )
                                            .child(crate::ui::controls::status_label(
                                                sev_label,
                                                palette.text_secondary,
                                                status_tone,
                                                palette,
                                            )),
                                    )
                                    .when(show_inline_reason, |col| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(item.detail.clone()),
                                        )
                                    })
                                    .when(!item.detail.is_empty() && !show_inline_reason, |col| {
                                        col.child(Details::new(
                                            detail_id,
                                            tr(locale, "Details", "详情"),
                                            div()
                                                .pl_3p5()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(item.detail),
                                            palette,
                                        ))
                                    }),
                            )
                            .when_some(item.fix_action, |row, act| {
                                let lbl = if is_busy {
                                    tr(locale, "Working…", "处理中…")
                                        .to_owned()
                                } else {
                                    act.button_label_for(locale)
                                };
                                let btn_id = ElementId::Name(
                                    format!("env-fix-{}", item_id).into(),
                                );
                                let tone = match sev {
                                    EnvCheckSeverity::Blocking => ControlTone::Primary,
                                    EnvCheckSeverity::Ready => ControlTone::Ghost,
                                    _ => ControlTone::Secondary,
                                };
                                row.child(
                                    action_button(
                                        btn_id,
                                        lbl,
                                        tone,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(is_busy)
                                    .on_click(move |_, _, cx| {
                                            let id = item_id.clone();
                                            let a = act.clone();
                                            st_fix.update(cx, |s, cx| {
                                                s.run_env_fix_action(id, a, cx);
                                            });
                                        }),
                                )
                            })
                    }))
            }))
        })
        .into_any_element()

}

fn render_research_channels_env_card(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let readiness = store.research_channel_readiness(locale);
    let st_probe = app_state.clone();
    let st_open = app_state.clone();
    let (dot_col, status_lbl) = if readiness.api_ready && readiness.extension_online {
        (palette.success, tr(locale, "Ready", "已就绪"))
    } else if readiness.api_ready {
        (
            palette.success,
            tr(locale, "Search API ready · Extension offline", "搜索 API 可用 · 扩展离线"),
        )
    } else if readiness.extension_online {
        (palette.success, tr(locale, "Extension online", "浏览器扩展在线"))
    } else {
        (palette.warning, tr(locale, "Not configured", "待配置"))
    };

    h_flex()
        .id("env-research-channels-card")
        .w_full()
        .min_w_0()
        .py_3()
        .gap_3()
        .items_center()
        .justify_between()
        .border_t_1()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Web Research Channels", "深度研究检索通道")),
                        )
                        .child(crate::ui::controls::status_label(
                            status_lbl,
                            palette.text_secondary,
                            dot_col,
                            palette,
                        )),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(readiness.detail_line),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .child(
                    action_button(
                        "env-research-probe-btn",
                        tr(locale, "Probe", "检测"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_probe.update(cx, |s, cx| {
                            s.refresh_research_extension_status(cx);
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "env-research-configure-btn",
                        tr(locale, "Configure", "配置"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_open.update(cx, |s, cx| {
                            s.store.integrations_tab = IntegrationsTab::Browser;
                            s.store
                                .navigate_to_settings_tab(SettingsTab::Extensions, 0.0, false);
                            if s.store.http_client.gateway_config().is_some() {
                                s.refresh_gateway_integrations(cx);
                            }
                            cx.notify();
                        });
                    }),
                ),
        )
        .test_support()
        .into_any_element()
}

pub(super) fn render_settings_gateway_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let gw_history = store.live_gateway_approval_history.clone();
    let harness_history = store.resolved_harness_approvals();
    let _ = app_state;

    v_flex()
        .gap_6()
        .child(flat_section_heading(
            tr(locale, "Security", "安全"),
            Some(tr(
                locale,
                "Configure per-scenario permissions and review recent approval decisions. Built-in safety guards always protect credentials and docker.sock.",
                "管理各场景默认权限并查看本会话审批历史；核心凭据与 docker.sock 红线始终受内置安全守卫保护。",
            )),
            palette,
        ))
        .child(super::scenario_capabilities::render_scenario_capabilities_section(
            app_state, palette, cx,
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
                        .child(match locale {
                            Locale::ZhCn => format!(
                                "审批历史 ({})",
                                harness_history.len() + gw_history.len()
                            ),
                            Locale::EnUs => format!(
                                "Approval History ({})",
                                harness_history.len() + gw_history.len()
                            ),
                        }),
                )
                .when(
                    harness_history.is_empty() && gw_history.is_empty(),
                    |col| {
                        col.child(
                            div()
                                .py_4()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fs(12.5))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No completed approval decisions recorded in this session.",
                                    "本会话尚无已完成的审批记录。",
                                )),
                        )
                    },
                )
                .children(harness_history.into_iter().map(
                    |(_, _, tier, tool, preview, dec)| {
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
                                            .text_color(palette.text_primary)
                                            .child(format!("Harness · {tool}")),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_muted)
                                            .child(format!("{tier:?} · {preview}")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(palette.text_secondary)
                                    .child(dec.label_for(locale)),
                            )
                    },
                ))
                .children(gw_history.into_iter().map(|appr| {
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
                                        .text_color(palette.text_primary)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "网关 · {}",
                                                appr.capability_name
                                            ),
                                            Locale::EnUs => format!(
                                                "Gateway · {}",
                                                appr.capability_name
                                            ),
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(12.0))
                                        .text_color(palette.text_muted)
                                        .child(appr.side_effects_hint),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_secondary)
                                .child(appr.status),
                        )
                })),
        )
        .into_any_element()
}

pub(super) fn render_settings_models_tab(
    app_state: &Entity<AppState>,
    remote_url_in: &Entity<InputState>,
    remote_tok_in: &Entity<InputState>,
    remote_relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let st_refresh = app_state.clone();
    let st_restore = app_state.clone();
    let st_retake = app_state.clone();
    let st_offline_rec = app_state.clone();
    let st_restart_svc = app_state.clone();

    let gw_disconnected = live_status.is_none();
    let proxy_summary = match &live_status {
        Some(st) => match st.system_proxy.state {
            qioqio_contract::api::HealthState::Ok => tr(
                locale,
                "System proxy takeover is active. Changes affect OS-level proxy settings and require confirmation.",
                "系统代理接管当前已开启。此项变更会影响操作系统级代理设置，需经显式确认。",
            ),
            qioqio_contract::api::HealthState::Disabled => tr(
                locale,
                "Optional system proxy takeover is off (normal for direct workspace use). Enabling affects OS-level proxy settings.",
                "可选系统代理接管未启用（直连工作区模式下的正常状态）。开启会影响操作系统级代理设置。",
            ),
            _ => tr(
                locale,
                "System proxy requires attention. Use Restore System Proxy to revert cleanly.",
                "系统代理状态异常，请点击「恢复系统代理」以安全回滚。",
            ),
        },
        None => tr(
            locale,
            "qioqiod is not connected. Start the local background service to manage proxy and network routing.",
            "qioqiod 未连接。请先启动本地后台服务以管理代理与网络路由。",
        ),
    };
    let remote_url_has_val = !remote_url_in.read(cx).value().trim().is_empty();
    v_flex()
        .gap_5()
        .child(flat_section_heading(
            tr(locale, "Network", "网络"),
            Some(tr(
                locale,
                "Manage local proxy takeover, root CA, outbound remote connections, and inbound remote access.",
                "管理本地代理接管、根证书、连接远程服务与允许其他设备访问本机。",
            )),
            palette,
        ))
        .child(
            v_flex()
                .py_3p5()
                .gap_3()
                .border_t_1()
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
                                .child(tr(
                                    locale,
                                    "System Proxy Takeover",
                                    "系统代理接管",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_muted)
                                .child(proxy_summary),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            action_button(
                                "set-net-start-qioqiod",
                                tr(
                                    locale,
                                    "Start / Connect qioqiod",
                                    "启动 / 连接 qioqiod",
                                ),
                                if gw_disconnected {
                                    ControlTone::Primary
                                } else {
                                    ControlTone::Secondary
                                },
                                ControlSize::Default,
                                palette,
                            )
                            .on_click({
                                let st_start = st_restart_svc.clone();
                                move |_, _, cx| {
                                    st_start.update(cx, |s, cx| {
                                        s.start_or_connect_qioqiod(cx);
                                    });
                                }
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-refresh",
                                tr(
                                    locale,
                                    "Refresh Status",
                                    "刷新状态",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.refresh_gateway_control(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-restore",
                                t(locale, UiText::SettingsRestoreProxy),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(gw_disconnected)
                            .on_click(move |_, _, cx| {
                                st_restore.update(cx, |s, cx| {
                                    s.run_gateway_proxy_action(true, cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-retake",
                                tr(
                                    locale,
                                    "Re-apply Proxy",
                                    "重新应用代理",
                                ),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(gw_disconnected)
                            .on_click(move |_, _, cx| {
                                st_retake.update(cx, |s, cx| {
                                    s.run_gateway_proxy_action(false, cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-restart-svc",
                                tr(
                                    locale,
                                    "Restart Service",
                                    "重启后台服务",
                                ),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(gw_disconnected)
                            .on_click(move |_, _, cx| {
                                st_restart_svc.update(cx, |s, cx| {
                                    s.restart_local_daemon(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-offline-recovery",
                                t(locale, UiText::SettingsOfflineRestore),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_offline_rec.update(cx, |s, cx| {
                                    s.store.delete_confirm_modal =
                                        Some(DeleteConfirmTarget::RestoreProxy);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child({
            let ca_status = crate::infra::service::inspect_local_ca_status();
            let ca_path_str = ca_status.cert_path.display().to_string();
            let ca_path_copy = ca_path_str.clone();
            let st_ca_init = app_state.clone();
            v_flex()
                .py_3p5()
                .gap_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Local Gateway Root CA",
                                            "本地网关根证书 (CA)",
                                        )),
                                )
                                .child(crate::ui::controls::status_label(
                                    if ca_status.initialized {
                                        tr(locale, "Initialized", "已初始化")
                                    } else {
                                        tr(locale, "Not initialized", "未初始化")
                                    },
                                    if ca_status.initialized {
                                        palette.text_secondary
                                    } else {
                                        palette.text_muted
                                    },
                                    if ca_status.initialized {
                                        palette.success
                                    } else {
                                        palette.text_muted
                                    },
                                    palette,
                                )),
                        )
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(if ca_status.initialized {
                                    ca_path_str
                                } else {
                                    match locale {
                                        Locale::ZhCn => format!("预期路径：{ca_path_str}"),
                                        Locale::EnUs => format!("Expected path: {ca_path_str}"),
                                    }
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            action_button(
                                "set-net-ca-init",
                                if ca_status.initialized {
                                    tr(
                                        locale,
                                        "Verify / Re-check CA",
                                        "校验 / 重检根证书",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Initialize Local CA",
                                        "初始化本地根证书",
                                    )
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_ca_init.update(cx, |s, cx| {
                                    s.init_local_ca(cx);
                                });
                            }),
                        )
                        .when(ca_status.initialized, |row| {
                            row.child(
                                crate::ui::controls::QuietCopyButton::new(
                                    "set-net-ca-copy",
                                    tr(
                                        locale,
                                        "Copy CA Path",
                                        "复制证书路径",
                                    ),
                                    ca_path_copy,
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                ),
                            )
                        }),
                )
        })
        .child({
            let url_in_conn = remote_url_in.clone();
            let tok_in_conn = remote_tok_in.clone();
            let url_in_save = remote_url_in.clone();
            let st_ws_conn = app_state.clone();
            let st_ws_save = app_state.clone();
            let saved_remotes = cfg.remote_daemons.clone();
            let ssh_config_hosts = crate::infra::ssh_config::discover_ssh_config_hosts();
            v_flex()
                .py_3p5()
                .gap_3()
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
                                .child(tr(
                                    locale,
                                    "Connect to Remote Service (SSH / WebSocket)",
                                    "连接远程服务（SSH / WebSocket）",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Outbound connection to a remote ssh:// or ws:// / wss:// daemon. Saved targets store addresses only; tokens stay in memory.",
                                    "从本机出站连接到远端 ssh:// 或 ws:// / wss:// 守护进程。已保存目标仅保留地址，令牌仅驻留内存。",
                                )),
                        ),
                )
                .when(!ssh_config_hosts.is_empty(), |col| {
                    let host_count = ssh_config_hosts.len();
                    let label = match locale {
                        Locale::ZhCn => format!("从 ~/.ssh/config 填入 ({host_count})"),
                        Locale::EnUs => format!("Quick-fill from ~/.ssh/config ({host_count})"),
                    };
                    col.child(Details::new(
                        "set-net-ssh-quickfill",
                        label,
                        h_flex()
                            .w_full()
                            .pt_1()
                            .flex_wrap()
                            .gap_1p5()
                            .children(ssh_config_hosts.into_iter().take(12).enumerate().map(
                                |(idx, entry)| {
                                    let uri = entry.default_ssh_uri();
                                    let detail = entry.display_detail();
                                    let label = if detail.is_empty() || detail == entry.alias {
                                        entry.alias.clone()
                                    } else {
                                        format!("{} · {detail}", entry.alias)
                                    };
                                    let url_in_pick = remote_url_in.clone();
                                    action_button(
                                        ElementId::Name(
                                            format!("set-net-ssh-cfg-{idx}").into(),
                                        ),
                                        label,
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, window, cx| {
                                        let target_uri = uri.clone();
                                        url_in_pick.update(cx, |i, cx| {
                                            i.set_value(target_uri, window, cx);
                                        });
                                    })
                                },
                            )),
                        palette,
                    ))
                })
                .child(
                    h_flex()
                        .gap_3()
                        .items_end()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(220.0))
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Remote Address (ssh:// or ws:// / wss://)",
                                            "远程地址（ssh:// 或 ws:// / wss://）",
                                        )),
                                )
                                .child(with_input_edit_context_menu(
                                    Input::new(remote_url_in).small(),
                                    remote_url_in,
                                    app_state,
                                )),
                        )
                        .child(
                            v_flex()
                                .w(px(270.0))
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Session Token (optional, memory only)",
                                            "会话令牌（可选，仅驻留内存）",
                                        )),
                                )
                                .child(with_input_edit_context_menu(
                                    Input::new(remote_tok_in).small(),
                                    remote_tok_in,
                                    app_state,
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            action_button(
                                "set-net-ws-connect",
                                tr(locale, "Connect", "连接"),
                                if !gw_disconnected && remote_url_has_val {
                                    ControlTone::Primary
                                } else {
                                    ControlTone::Secondary
                                },
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(!remote_url_has_val)
                            .on_click(move |_, window, cx| {
                                let ws_url = url_in_conn.read(cx).value().to_string();
                                let tok_raw = tok_in_conn.read(cx).value().to_string();
                                tok_in_conn.update(cx, |i, cx| {
                                    i.set_value("", window, cx);
                                });
                                let tok = if tok_raw.trim().is_empty() {
                                    None
                                } else {
                                    Some(tok_raw.trim().to_owned())
                                };
                                st_ws_conn.update(cx, |s, cx| {
                                    s.attach_remote_ws_session(ws_url, tok, cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "set-net-ws-save",
                                tr(
                                    locale,
                                    "Save Target",
                                    "保存目标",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(!remote_url_has_val)
                            .on_click(move |_, _, cx| {
                                    let ws_url = url_in_save.read(cx).value().to_string();
                                    let host_label = ws_url
                                        .trim()
                                        .trim_start_matches("ssh://")
                                        .trim_start_matches("wss://")
                                        .trim_start_matches("ws://")
                                        .split('/')
                                        .next()
                                        .unwrap_or("remote-daemon")
                                        .to_owned();
                                    st_ws_save.update(cx, |s, cx| {
                                        let _ = s.store.add_remote_daemon_profile(host_label, ws_url);
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .when(!saved_remotes.is_empty(), |col| {
                    col.child(
                        v_flex()
                            .pt_1()
                            .gap_1()
                            .children(saved_remotes.into_iter().enumerate().map(|(idx, prof)| {
                                let ws_for_conn = prof.ws_url.clone();
                                let bin_for_conn = prof.remote_binary.clone();
                                let badge_text = prof.transport_badge();
                                let tok_in_saved = remote_tok_in.clone();
                                let st_c = app_state.clone();
                                let st_rm = app_state.clone();
                                h_flex()
                                    .py_2()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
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
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded(px(4.0))
                                                            .bg(palette.bg_surface)
                                                            .border_1()
                                                            .border_color(palette.border_subtle)
                                                            .text_size(palette.fs(10.5))
                                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                            .text_color(palette.text_secondary)
                                                            .child(badge_text),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.5))
                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary)
                                                            .truncate()
                                                            .child(prof.name),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.5))
                                                    .text_color(palette.text_muted)
                                                    .truncate()
                                                    .child(prof.ws_url),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("set-net-ws-saved-conn-{idx}").into(),
                                                    ),
                                                    tr(
                                                        locale,
                                                        "Connect",
                                                        "连接",
                                                    ),
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    let url = ws_for_conn.clone();
                                                    let bin = bin_for_conn.clone();
                                                    let tok_raw = tok_in_saved.read(cx).value().to_string();
                                                    tok_in_saved.update(cx, |i, cx| {
                                                        i.set_value("", window, cx);
                                                    });
                                                    let tok = if tok_raw.trim().is_empty() {
                                                        None
                                                    } else {
                                                        Some(tok_raw.trim().to_owned())
                                                    };
                                                    st_c.update(cx, |s, cx| {
                                                        s.attach_remote_endpoint(url, tok, bin, cx);
                                                    });
                                                }),
                                            )
                                            .child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("set-net-ws-saved-rm-{idx}").into(),
                                                    ),
                                                    tr(
                                                        locale,
                                                        "Remove",
                                                        "移除",
                                                    ),
                                                    ControlTone::Ghost,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    st_rm.update(cx, |s, cx| {
                                                        s.store.remove_remote_daemon_profile(idx);
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    )
                            })),
                    )
                })
        })
        .child(super::remote_hub_panel::render_remote_hub_settings_section(
            app_state,
            remote_relay_url_in,
            palette,
            cx,
        ))
        .into_any_element()

}
