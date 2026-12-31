use super::*;

pub(super) fn render_layout_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    system_is_dark: bool,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let is_dark = store.config.theme_mode.resolve_dark(system_is_dark);
    let is_compact = store.config.density == UiDensity::Compact;
    let sidebar_open = store.sidebar_open;
    let terminal_open = store.terminal_open;
    let http_mode = store.http_client.mode();
    let live_gw = store.http_client.gateway_config();
    let live_session_id = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());
    let probe = store.last_http_probe.clone();
    let probe_err = store.last_http_error.clone();

    let st_theme = app_state.clone();
    let st_density = app_state.clone();
    let st_sb = app_state.clone();
    let st_term = app_state.clone();
    let st_welcome = app_state.clone();
    let st_probe = app_state.clone();
    let st_gw_connect = app_state.clone();
    let st_gw_disconnect = app_state.clone();
    let st_harness_detach = app_state.clone();

    v_flex()
        .gap_3()
        .child(super::showcases::render_theme_and_locale_section(
            app_state,
            palette,
            system_is_dark,
            cx,
        ))
        .child(
            v_flex()
                .gap_2()
                .child(section_title(
                    tr(locale, "Visual & panel toggles", "视觉与面板开关"),
                    palette,
                ))
                .child(
                    Switch::new("dev-sw-dark")
                        .checked(is_dark)
                        .label(tr(
                            locale,
                            "Dark theme (QioQio Midnight)",
                            "深色主题（QioQio Midnight）",
                        ))
                        .on_change(move |_, window, cx| {
                            let next = st_theme.update(cx, |s, cx| {
                                s.store.toggle_theme();
                                let m = s.store.config.theme_mode;
                                cx.notify();
                                m
                            });
                            let sys_dark = matches!(
                                window.appearance(),
                                gpui_kit::WindowAppearance::Dark
                                    | gpui_kit::WindowAppearance::VibrantDark
                            );
                            apply_desktop_theme_resolved(next.resolve(sys_dark), cx);
                        }),
                )
                .child(
                    Switch::new("dev-sw-compact")
                        .checked(is_compact)
                        .label(tr(locale, "Compact Sidebar Density", "紧凑侧边栏密度"))
                        .on_change(move |_, _, cx| {
                            st_density.update(cx, |s, cx| {
                                s.store.toggle_density();
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Switch::new("dev-sw-sidebar")
                        .checked(sidebar_open)
                        .label(tr(locale, "Left Thread Sidebar", "左侧对话侧边栏"))
                        .on_change(move |checked, _, cx| {
                            let val = *checked;
                            st_sb.update(cx, |s, cx| {
                                s.store.sidebar_open = val;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Switch::new("dev-sw-term")
                        .checked(terminal_open)
                        .label(tr(
                            locale,
                            "Bottom Alacritty Terminal Drawer",
                            "底部 Alacritty 终端抽屉",
                        ))
                        .on_change(move |checked, _, cx| {
                            let val = *checked;
                            st_term.update(cx, |s, cx| {
                                s.store.terminal_open = val;
                                if val {
                                    s.ensure_active_terminal_pty(cx);
                                }
                                cx.notify();
                            });
                        }),
                )
                .child(
                    action_button(
                        "dev-open-welcome",
                        tr(
                            locale,
                            "Preview Welcome / Agent Onboarding",
                            "预览欢迎页 / Agent 引导",
                        ),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Sparkles))
                    .on_click(move |_, _, cx| {
                            st_welcome.update(cx, |s, cx| {
                                s.store.onboarding_open = true;
                                cx.notify();
                            });
                        }),
                ),
        )
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(
                        locale,
                        "qioqiod Gateway & Harness transport",
                        "qioqiod 网关与 Harness 传输",
                    ),
                    palette,
                ))
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(if live_gw.is_some() {
                            palette.success
                        } else {
                            palette.text_muted
                        })
                        .child(match &live_gw {
                            Some(cfg) => match locale {
                                Locale::ZhCn => format!("网关: 在线 ({})", cfg.base_url),
                                Locale::EnUs => format!("Gateway: Live ({})", cfg.base_url),
                            },
                            None => tr(locale, "Gateway: Mock simulator", "网关：Mock 模拟器")
                                .to_owned(),
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(if live_session_id.is_some() {
                            palette.success
                        } else {
                            palette.text_muted
                        })
                        .child(match &live_session_id {
                            Some(sid) => match locale {
                                Locale::ZhCn => format!("Harness IPC: 已附着 ({sid})"),
                                Locale::EnUs => format!("Harness IPC: Attached ({sid})"),
                            },
                            None => tr(
                                locale,
                                "Harness IPC: Detached (Mock stream)",
                                "Harness IPC: 未附着（模拟流）",
                            )
                            .to_owned(),
                        }),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            action_button(
                                "dev-gw-live",
                                tr(
                                    locale,
                                    "Connect qioqiod (:18082)",
                                    "连接 qioqiod (:18082)",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let default_url = format!(
                                    "http://{}:{}",
                                    qioqio_contract::BIND_HOST,
                                    qioqio_contract::DEFAULT_CONTROL_PORT
                                );
                                st_gw_connect.update(cx, |s, cx| {
                                    let tok = s.store.config.gateway_token_path.clone();
                                    s.configure_gateway_endpoint(Some(default_url), tok, cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "dev-gw-mock",
                                tr(locale, "Use Mock HTTP", "使用 Mock HTTP"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_gw_disconnect.update(cx, |s, cx| {
                                    s.configure_gateway_endpoint(None, None, cx);
                                });
                            }),
                        )
                        .when(live_session_id.is_some(), |this| {
                            this.child(
                                action_button(
                                    "dev-harness-detach",
                                    tr(locale, "Detach Harness", "断开 Harness"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_harness_detach.update(cx, |s, cx| {
                                        s.disconnect_harness_session(cx);
                                    });
                                }),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(MockHttpMode::ALL.into_iter().map(|m| {
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("dev-http-{m:?}").into()),
                                m.label_for(locale),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(m == http_mode)
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| s.set_http_mode(m, cx));
                            })
                        })),
                )
                .child(
                    action_button(
                        "dev-http-probe",
                        if live_gw.is_some() {
                            tr(
                                locale,
                                "Probe Live Gateway /api/health",
                                "探测实时网关 /api/health",
                            )
                        } else {
                            tr(locale, "Send Mock Health Probe", "发送模拟健康检查探测")
                        },
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Globe))
                    .on_click(move |_, _, cx| {
                            st_probe.update(cx, |s, cx| {
                                s.run_http_probe(cx);
                            });
                        }),
                )
                .when_some(probe, |this, resp| {
                    this.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.bg_code)
                            .border_1()
                            .border_color(if resp.ok {
                                palette.success
                            } else {
                                palette.warning
                            })
                            .text_size(palette.fs(11.0))
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "HTTP {} ({}ms) · {}",
                                resp.status, resp.latency_ms, resp.message
                            )),
                    )
                })
                .when_some(probe_err, |this, err| {
                    this.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(palette.danger_soft)
                            .border_1()
                            .border_color(palette.danger)
                            .text_size(palette.fs(11.0))
                            .text_color(palette.danger)
                            .child(err),
                    )
                }),
        )
}
