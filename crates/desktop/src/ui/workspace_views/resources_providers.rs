use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn populate_and_open_provider_edit(
    p: &GatewayProviderSummary,
    edit_name_in: &Entity<InputState>,
    edit_url_in: &Entity<InputState>,
    edit_key_in: &Entity<InputState>,
    edit_model_in: &Entity<InputState>,
    edit_limits: &crate::ui::provider_modal::LimitInputs,
    app_state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) {
    edit_name_in.update(cx, |i, cx| {
        i.set_value(p.display_name(), window, cx);
    });
    edit_url_in.update(cx, |i, cx| {
        i.set_value(&p.base_url, window, cx);
    });
    edit_key_in.update(cx, |i, cx| {
        i.set_value("", window, cx);
    });
    let initial_model = p
        .discovered_models
        .as_ref()
        .and_then(|ms| ms.iter().find(|m| !m.trim().is_empty()).cloned())
        .unwrap_or_else(|| {
            crate::ui::provider_modal::default_test_model_for_provider(
                &p.id,
                &p.protocol,
                &p.base_url,
            )
            .to_owned()
        });
    let initial_model = p.model_limits.keys().next().cloned().unwrap_or(initial_model);
    edit_limits.load(
        p.model_limits
            .get(&initial_model)
            .copied()
            .unwrap_or_default(),
        window,
        cx,
    );
    edit_model_in.update(cx, |i, cx| {
        i.set_value(initial_model, window, cx);
    });
    app_state.update(cx, |s, cx| {
        s.store.editing_provider_id = Some(p.id.clone());
        s.store.provider_modal_tab = if p.is_local() {
            ProviderModalTab::LocalServer
        } else {
            ProviderModalTab::ApiKey
        };
        s.store.add_provider_protocol = p.protocol.clone();
        s.store.invalidate_provider_probe();
        s.store.provider_key_origin = None;
        s.store.add_provider_open = true;
        cx.notify();
    });
}

fn subscription_auth_status_display(
    status: qioqio_contract::api::SubscriptionAuthStatus,
    locale: Locale,
    palette: &DesktopPalette,
) -> (&'static str, gpui_kit::Hsla) {
    use qioqio_contract::api::SubscriptionAuthStatus;
    match status {
        SubscriptionAuthStatus::Active => (tr(locale, "Active", "正常"), palette.success),
        SubscriptionAuthStatus::Expiring => {
            (tr(locale, "Expiring soon", "即将过期"), palette.warning)
        }
        SubscriptionAuthStatus::Pending => (tr(locale, "Pending", "待验证"), palette.warning),
        SubscriptionAuthStatus::Expired => (tr(locale, "Expired", "已过期"), palette.danger),
        SubscriptionAuthStatus::ReauthRequired => {
            (tr(locale, "Re-auth required", "需重新登录"), palette.danger)
        }
        SubscriptionAuthStatus::Revoked => (tr(locale, "Revoked", "已吊销"), palette.danger),
        SubscriptionAuthStatus::Error => (tr(locale, "Error", "异常"), palette.danger),
        SubscriptionAuthStatus::Disabled => (tr(locale, "Disabled", "已停用"), palette.text_muted),
    }
}

pub(super) fn render_providers_tab(
    app_state: &Entity<AppState>,
    inputs: &WorkspaceViewInputs<'_>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let live_gw = store.http_client.gateway_config();
    let live_providers = store.live_providers.clone();
    let selected_pid = store.selected_provider_id.clone();
    let cred_modal_open = store.credential_scan_modal_open;
    let detected_creds = store.detected_local_credentials.clone();
    let scanning_creds = store.scanning_local_credentials;
    let live_subs = store.live_subscriptions.clone();
    let live_err = store.live_providers_error.clone();
    let st_refresh = app_state.clone();
    let st_toggle_add = app_state.clone();
    let name_in = inputs.provider_name.clone();
    let url_in = inputs.provider_url.clone();
    let add_key_in = inputs.add_provider_key.clone();
    let test_model_in = inputs.provider_test_model.clone();
    let prov_search_in = inputs.provider_search.clone();
    let prov_search_query = store.provider_search_query.trim().to_ascii_lowercase();

    let conn_sub = match &live_gw {
        Some(_) => tr(
            locale,
            "Connected to local qioqiod gateway.",
            "已连接本地 qioqiod 网关。",
        )
        .to_owned(),
        None => tr(
            locale,
            "qioqiod is offline; showing local cached configuration.",
            "qioqiod 未连接，以下为本地缓存配置。",
        )
        .to_owned(),
    };
    let st_start_gw = app_state.clone();
    let st_scan_creds = app_state.clone();
    let st_open_scan_banner = app_state.clone();
    let gw_disconnected = live_gw.is_none();
    let tpl_name_in = name_in.clone();
    let tpl_url_in = url_in.clone();
    let tpl_key_in = add_key_in.clone();
    let tpl_model_in = test_model_in.clone();
    let tpl_limits = inputs.provider_limits.clone();
    let existing_ready_ids: std::collections::HashSet<String> =
        live_providers
            .iter()
            .filter(|p| p.key_stored || p.is_local())
            .map(|p| p.id.clone())
            .chain(
                live_subs
                    .iter()
                    .filter(|s| s.token_stored && s.enabled)
                    .map(|s| s.id.clone()),
            )
            .collect();
    let unimported_count = detected_creds
        .iter()
        .filter(|c| !existing_ready_ids.contains(&c.provider_id))
        .count();

    v_flex()
        .gap_5()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(flat_section_heading(
                            tr(locale, "Providers", "供应商"),
                            Some(&conn_sub),
                            palette,
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .gap_2()
                        .when(gw_disconnected, |row| {
                            row.child(
                                action_button(
                                    "res-prov-start-daemon",
                                    t(locale, UiText::ProvidersStartDaemon),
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
                                "res-prov-scan-creds",
                                if scanning_creds {
                                    t(locale, UiText::ProvidersScanning)
                                } else {
                                    t(locale, UiText::ProvidersScanCredentials)
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(scanning_creds)
                            .on_click(move |_, _, cx| {
                                st_scan_creds.update(cx, |s, cx| {
                                    s.store.credential_scan_modal_open = true;
                                    s.scan_local_credentials(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "res-prov-refresh",
                                t(locale, UiText::ProvidersRefresh),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    if s.store.http_client.gateway_config().is_none()
                                        && let Some(ep) = crate::infra::service::discover_local_gateway_endpoint()
                                    {
                                        s.store.http_client.configure_gateway(Some(ep));
                                    }
                                    s.refresh_gateway_providers(cx);
                                    s.scan_local_credentials(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "res-prov-add-toggle",
                                t(locale, UiText::ProvidersAddProvider),
                                if gw_disconnected { ControlTone::Secondary } else { ControlTone::Primary },
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                    let tpl = &PROVIDER_TEMPLATES[0];
                                    tpl_name_in.update(cx, |i, cx| {
                                        i.set_value(tpl.name, window, cx);
                                    });
                                    tpl_url_in.update(cx, |i, cx| {
                                        i.set_value(tpl.base_url, window, cx);
                                    });
                                    tpl_key_in.update(cx, |i, cx| {
                                        i.set_value("", window, cx);
                                    });
                                    tpl_limits.load(Default::default(), window, cx);
                                    tpl_model_in.update(cx, |i, cx| {
                                        i.set_value(tpl.default_test_model, window, cx);
                                    });
                                    st_toggle_add.update(cx, |s, cx| {
                                        s.store.add_provider_open = true;
                                        s.store.editing_provider_id = None;
                                        s.store.provider_modal_tab =
                                            ProviderModalTab::ApiKey;
                                        s.store.add_provider_template = 0;
                                        s.store.add_provider_protocol =
                                            tpl.protocol.to_owned();
                                        s.store.invalidate_provider_probe();
                                        s.store.provider_key_origin = None;
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        // Compact detected-credentials notice bar -> opens CredentialScanModal
        .when(unimported_count > 0 && !cred_modal_open, |col| {
            col.child(
                h_flex()
                    .id("res-open-scan-modal")
                    .w_full()
                    .min_w_0()
                    .px_3p5()
                    .py_2p5()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .rounded_lg()
                    .bg(palette.accent_soft.opacity(0.45))
                    .border_1()
                    .border_color(palette.accent.opacity(0.28))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Icon::new(LucideIcon::KeyRound)
                                    .size(palette.icon(14.0))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(match locale {
                                        Locale::ZhCn => {
                                            format!("发现 {unimported_count} 项本机凭据待导入")
                                        }
                                        Locale::EnUs => format!(
                                            "{unimported_count} local credential(s) ready to import"
                                        ),
                                    }),
                            ),
                    )
                    .child(
                        action_button(
                            "res-open-scan-modal-btn",
                            t(locale, UiText::ModalReviewAndImport),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_open_scan_banner.update(cx, |s, cx| {
                                s.store.credential_scan_modal_open = true;
                                cx.notify();
                            });
                        }),
                    )
                    .test_support(),
            )
        })
        .children(live_err.map(|err| {
            gpui_kit::component::alert::Alert::error("providers-load-error", err)
        }))
        // Recessed Rounded Search Bar + Framed Provider Surface Card
        .child(
            h_flex()
                .w_full()
                .h(px(36.0))
                .items_center()
                .gap_2()
                .px_3()
                .rounded_xl()
                .bg(palette.bg_sidebar)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    Icon::new(LucideIcon::Search)
                        .size(palette.icon(14.0))
                        .text_color(palette.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(with_input_edit_context_menu(
                            Input::new(&prov_search_in).small().appearance(false),
                            &prov_search_in,
                            app_state,
                        )),
                ),
        )
        .child({
            let filtered_providers: Vec<&GatewayProviderSummary> = live_providers
                .iter()
                .filter(|p| {
                    prov_search_query.is_empty()
                        || p.display_name().to_ascii_lowercase().contains(&prov_search_query)
                        || p.base_url.to_ascii_lowercase().contains(&prov_search_query)
                        || p.protocol.to_ascii_lowercase().contains(&prov_search_query)
                })
                .collect();
            let total_rows = filtered_providers.len();

            v_flex()
                .w_full()
                .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                .overflow_hidden()
                .when(filtered_providers.is_empty(), |this| {
                    this.child(
                        crate::ui::controls::empty_state(t(locale, UiText::ProvidersEmptyHint)),
                    )
                })
                .children(filtered_providers.into_iter().enumerate().map(|(row_idx, prov)| {
                    let is_last = row_idx + 1 == total_rows;
                    let pid = prov.id.clone();
                    let pid_test = prov.id.clone();
                    let prov_for_edit = prov.clone();
                    let pid_del = prov.id.clone();
                    let pname_del = prov.display_name().to_owned();
                    let is_selected = selected_pid.as_deref() == Some(prov.id.as_str());
                    let st_sel = app_state.clone();
                    let st_test_row = app_state.clone();
                    let st_edit_row = app_state.clone();
                    let st_del_row = app_state.clone();
                    let edit_name_in = name_in.clone();
                    let edit_url_in = url_in.clone();
                    let edit_key_in = add_key_in.clone();
                    let edit_model_in = test_model_in.clone();
                    let edit_limits = inputs.provider_limits.clone();
                    let (dot_color, status_fg, status_text) = if !prov.enabled {
                        (
                            palette.text_muted,
                            palette.text_muted,
                            tr(locale, "Disabled", "已停用").to_owned(),
                        )
                    } else if prov.health.eq_ignore_ascii_case("down") {
                        (
                            palette.danger,
                            palette.danger,
                            tr(locale, "Unreachable", "不可达").to_owned(),
                        )
                    } else if prov.key_stored {
                        if gw_disconnected {
                            (
                                palette.text_muted,
                                palette.text_secondary,
                                tr(locale, "Key stored · Offline", "已存密钥 · 离线").to_owned(),
                            )
                        } else {
                            let latency = prov
                                .p50
                                .map(|ms| format!(" · {:.0} ms", ms))
                                .unwrap_or_default();
                            (
                                palette.success,
                                palette.text_secondary,
                                match locale {
                                    Locale::ZhCn => format!("已存密钥{latency}"),
                                    Locale::EnUs => format!("Key stored{latency}"),
                                },
                            )
                        }
                    } else if prov.is_local() {
                        if gw_disconnected {
                            (
                                palette.text_muted,
                                palette.text_secondary,
                                tr(locale, "Local · Offline", "本地服务 · 离线").to_owned(),
                            )
                        } else {
                            (
                                palette.success,
                                palette.text_secondary,
                                tr(locale, "Local · Ready", "本地服务 · 就绪").to_owned(),
                            )
                        }
                    } else {
                        (
                            palette.warning,
                            palette.warning,
                            tr(locale, "API key needed", "需配置密钥").to_owned(),
                        )
                    };

                    h_flex()
                        .id(ElementId::Name(format!("res-prov-row-{}", prov.id).into()))
                        .cursor_pointer()
                        .pl_2p5()
                        .pr_3()
                        .py_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .bg(if is_selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if is_selected {
                                s
                            } else {
                                s.bg(palette.bg_row_hover.opacity(0.72))
                            }
                        })
                        .when(!is_last, |row| {
                            row.border_b_1().border_color(palette.border_subtle)
                        })
                        .on_click(move |_, _, cx| {
                            let id = pid.clone();
                            st_sel.update(cx, |s, cx| {
                                s.store.selected_provider_id = Some(id);
                                s.store.provider_confirm_remove_id = None;
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .gap_2p5()
                                .items_center()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .w(px(3.0))
                                        .h(px(22.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(if is_selected {
                                            palette.accent
                                        } else {
                                            gpui_kit::transparent_black()
                                        }),
                                )
                                .child(provider_monogram_badge(prov, palette))
                                .child(
                                    v_flex()
                                        .gap_0p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(palette.fs(13.5))
                                                .font_weight(if is_selected {
                                                    gpui_kit::FontWeight::SEMIBOLD
                                                } else {
                                                    gpui_kit::FontWeight::MEDIUM
                                                })
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(prov.display_name().to_owned()),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(format!(
                                                    "{} · {}",
                                                    friendly_protocol(&prov.protocol, locale),
                                                    display_host(&prov.base_url)
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .flex_shrink_0()
                                .child(crate::ui::controls::status_label(
                                    status_text,
                                    status_fg,
                                    dot_color,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .w(px(1.0))
                                        .h(px(14.0))
                                        .bg(palette.border_subtle),
                                )
                                .child(
                                    h_flex()
                                        .gap_0p5()
                                        .items_center()
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("res-prov-test-{}", prov.id).into(),
                                                ),
                                                t(locale, UiText::ProvidersTest),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let id = pid_test.clone();
                                                st_test_row.update(cx, |s, cx| {
                                                    s.test_gateway_provider(id, false, cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("res-prov-edit-{}", prov.id).into(),
                                                ),
                                                t(locale, UiText::ProvidersEdit),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                populate_and_open_provider_edit(
                                                    &prov_for_edit,
                                                    &edit_name_in,
                                                    &edit_url_in,
                                                    &edit_key_in,
                                                    &edit_model_in,
                                                    &edit_limits,
                                                    &st_edit_row,
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child({
                                            let del_id = ElementId::Name(
                                                format!("res-prov-del-{}", prov.id).into(),
                                            );
                                            let del_btn = if is_selected {
                                                crate::ui::controls::row_icon_button(
                                                    del_id,
                                                    LucideIcon::Trash,
                                                    ControlSize::Compact,
                                                    palette,
                                                    cx,
                                                )
                                            } else {
                                                icon_button(
                                                    del_id,
                                                    LucideIcon::Trash,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                            };
                                            del_btn
                                                .tooltip(t(locale, UiText::ProvidersDelete))
                                                .on_click(move |_, _, cx| {
                                                    let id = pid_del.clone();
                                                    let name = pname_del.clone();
                                                    st_del_row.update(cx, |s, cx| {
                                                        s.store.delete_confirm_modal = Some(
                                                            DeleteConfirmTarget::Provider {
                                                                id,
                                                                name,
                                                            },
                                                        );
                                                        cx.notify();
                                                    });
                                                })
                                        }),
                                ),
                        )
                }))
        })
        // Subscription Accounts (OAuth Login -> opens AddProviderModal OAuth tab)
        .child({
            let st_codex_dev = app_state.clone();
            let st_codex_pkce = app_state.clone();
            let st_claude_pkce = app_state.clone();

            v_flex()
                .id("res-subscriptions-section")
                .w_full()
                .min_w_0()
                .pt_2()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(220.0))
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(palette.fs(13.0))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(t(locale, UiText::ProvidersSubscriptionsTitle)),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .child(t(locale, UiText::ProvidersSubscriptionsSub)),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .child(
                                    action_button(
                                        "res-oauth-codex-device",
                                        t(locale, UiText::ProvidersOAuthCodexDevice),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_codex_dev.update(cx, |s, cx| {
                                            s.start_oauth_login(
                                                "openai_chatgpt",
                                                "Codex / ChatGPT OAuth",
                                                "device_auth",
                                                cx,
                                            );
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "res-oauth-codex-pkce",
                                        t(locale, UiText::ProvidersOAuthCodexBrowser),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_codex_pkce.update(cx, |s, cx| {
                                            s.start_oauth_login(
                                                "openai_chatgpt",
                                                "Codex / ChatGPT OAuth",
                                                "oauth_pkce",
                                                cx,
                                            );
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "res-oauth-claude-pkce",
                                        t(locale, UiText::ProvidersOAuthClaude),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_claude_pkce.update(cx, |s, cx| {
                                            s.start_oauth_login(
                                                "claude_oauth",
                                                "Claude Code OAuth",
                                                "oauth_pkce",
                                                cx,
                                            );
                                        });
                                    }),
                                ),
                        ),
                )
                .when(live_subs.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if gw_disconnected {
                                tr(
                                    locale,
                                    "qioqiod is offline. Start the local gateway to manage hosted OAuth subscriptions (imported local CLI OAuth credentials appear in the provider list above).",
                                    "qioqiod 未连接。启动本地网关后可管理托管 OAuth 订阅与自动续期（已导入的本机 CLI OAuth 凭据显示在上方供应商列表）。",
                                )
                            } else {
                                tr(
                                    locale,
                                    "No gateway-hosted OAuth subscriptions yet (imported local CLI OAuth credentials appear in the provider list above).",
                                    "暂无通过本地网关托管的 OAuth 订阅（从本机工具导入的 OAuth 凭据见上方供应商列表）。",
                                )
                            }),
                    )
                })
                .children(live_subs.into_iter().map(|sub| {
                    let sub_id_ref = sub.id.clone();
                    let sub_id_mod = sub.id.clone();
                    let sub_id_del = sub.id.clone();
                    let sub_label_del = sub.label.clone();
                    let st_sub_ref = app_state.clone();
                    let st_sub_mod = app_state.clone();
                    let st_sub_del = app_state.clone();
                    let subtitle = match (&sub.account_identity, &sub.plan_type) {
                        (Some(id), Some(plan)) => format!("{id} · {plan} · {}", sub.adapter_id),
                        (Some(id), None) => format!("{id} · {}", sub.adapter_id),
                        (None, Some(plan)) => format!("{plan} · {}", sub.adapter_id),
                        (None, None) => format!("{} · {}", sub.id, sub.adapter_id),
                    };
                    let model_cnt = sub.available_models.len();
                    h_flex()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(sub.label),
                                        )
                                        .child({
                                            let (lbl, col) = subscription_auth_status_display(
                                                sub.auth_status,
                                                locale,
                                                palette,
                                            );
                                            crate::ui::controls::status_label(
                                                lbl, col, col, palette,
                                            )
                                        })
                                        .when(model_cnt > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(match locale {
                                                        Locale::ZhCn => format!("{model_cnt} 个模型"),
                                                        Locale::EnUs => format!("{model_cnt} models"),
                                                    }),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(subtitle),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("res-sub-models-{}", sub_id_mod).into(),
                                        ),
                                        t(locale, UiText::ProvidersSubModels),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = sub_id_mod.clone();
                                        st_sub_mod.update(cx, |s, cx| {
                                            s.discover_subscription_models_action(id, cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("res-sub-refresh-{}", sub_id_ref).into(),
                                        ),
                                        t(locale, UiText::ProvidersSubRefresh),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = sub_id_ref.clone();
                                        st_sub_ref.update(cx, |s, cx| {
                                            s.refresh_subscription_account(id, cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("res-sub-del-{}", sub_id_del).into(),
                                        ),
                                        t(locale, UiText::ProvidersSubRemove),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = sub_id_del.clone();
                                        let label = sub_label_del.clone();
                                        st_sub_del.update(cx, |s, cx| {
                                            s.store.delete_confirm_modal = Some(
                                                DeleteConfirmTarget::Subscription {
                                                    id,
                                                    label,
                                                },
                                            );
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                }))
                .test_support()
        })
        // CLIProxyAPI-style Local API Proxy card for external agents
        .child({
            let proxy_base = live_gw
                .as_ref()
                .map(|ep| ep.base_url.trim_end_matches('/').to_owned())
                .unwrap_or_else(|| {
                    format!(
                        "http://127.0.0.1:{}",
                        crate::infra::service::resolve_control_port()
                    )
                });
            let proxy_token = live_gw
                .as_ref()
                .and_then(|ep| ep.bearer_token.clone())
                .or_else(crate::infra::service::read_control_token)
                .unwrap_or_else(|| "<qioqiod-token>".to_owned());
            let openai_env = format!(
                "export OPENAI_BASE_URL=\"{proxy_base}/v1\"\nexport OPENAI_API_KEY=\"{proxy_token}\""
            );
            let anthropic_env = format!(
                "export ANTHROPIC_BASE_URL=\"{proxy_base}\"\nexport ANTHROPIC_API_KEY=\"{proxy_token}\""
            );
            let curl_cmd = format!(
                "curl -s {proxy_base}/v1/models -H \"Authorization: Bearer {proxy_token}\""
            );

            v_flex()
                .id("res-local-proxy-panel")
                .w_full()
                .min_w_0()
                .p_3p5()
                .gap_2p5()
                .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                .child(
                    v_flex()
                        .gap(px(2.0))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.0))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(t(locale, UiText::ProvidersLocalProxyTitle)),
                                )
                                .child(crate::ui::controls::status_label(
                                    if gw_disconnected {
                                        tr(locale, "qioqiod offline", "未连接 qioqiod")
                                    } else {
                                        tr(locale, "Listening", "已监听")
                                    },
                                    if gw_disconnected {
                                        palette.text_muted
                                    } else {
                                        palette.text_secondary
                                    },
                                    if gw_disconnected {
                                        palette.text_muted
                                    } else {
                                        palette.success
                                    },
                                    palette,
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.5))
                                .text_color(palette.text_muted)
                                .child(t(locale, UiText::ProvidersLocalProxySub)),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "OpenAI API:     {proxy_base}/v1  (/chat/completions, /responses, /models)"
                                )),
                        )
                        .child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "Anthropic API:  {proxy_base}  (/v1/messages)"
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            crate::ui::controls::QuietCopyButton::new(
                                "res-proxy-copy-openai",
                                t(locale, UiText::ProvidersProxyCopyOpenAi),
                                openai_env,
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            ),
                        )
                        .child(
                            crate::ui::controls::QuietCopyButton::new(
                                "res-proxy-copy-anthropic",
                                t(locale, UiText::ProvidersProxyCopyAnthropic),
                                anthropic_env,
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            ),
                        )
                        .child(
                            crate::ui::controls::QuietCopyButton::new(
                                "res-proxy-copy-curl",
                                t(locale, UiText::ProvidersProxyCopyCurl),
                                curl_cmd,
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            ),
                        ),
                )
                .test_support()
        })
        // Vendor-prohibited reverse-proxy / credential-relay channels (permanently disabled)
        .child(
            v_flex()
                .pt_3()
                .gap_1()
                .child(
                    div()
                        .pb_1()
                        .text_size(palette.fs(13.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(t(locale, UiText::ProvidersUnsupportedTitle)),
                )
                .children(BLOCKED_ABUSE_CHANNELS.iter().map(|ch| {
                    h_flex()
                        .id(ElementId::Name(
                            format!("res-blocked-channel-{}", ch.id).into(),
                        ))
                        .cursor_not_allowed()
                        .opacity(0.76)
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .tooltip(|window, cx| {
                            Tooltip::new(ANTI_ABUSE_TOOLTIP)
                                .build(window, cx)
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child(ch.title),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(ch.official_reason_for(locale)),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("res-blocked-btn-{}", ch.id)
                                                .into(),
                                        ),
                                        t(locale, UiText::ProvidersDisabled),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(true),
                                ),
                        )
                })),
        )
        .into_any_element()

}
