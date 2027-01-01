use super::*;

fn format_kpi_count(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else {
        let digits = n.to_string();
        let mut out = String::with_capacity(digits.len() + digits.len() / 3);
        for (i, ch) in digits.chars().rev().enumerate() {
            if i > 0 && i % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        out.chars().rev().collect()
    }
}

fn request_status_label(
    status: qioqio_contract::api::RequestStatus,
    locale: Locale,
) -> &'static str {
    use qioqio_contract::api::RequestStatus;
    match status {
        RequestStatus::Ok => tr(locale, "OK", "正常"),
        RequestStatus::Error => tr(locale, "Error", "错误"),
        RequestStatus::Streaming => tr(locale, "Streaming", "流式传输"),
        RequestStatus::Tunnel => tr(locale, "Tunnel", "隧道"),
    }
}

fn request_strategy_label(
    strategy: qioqio_contract::api::RequestStrategy,
    locale: Locale,
) -> &'static str {
    use qioqio_contract::api::RequestStrategy;
    match strategy {
        RequestStrategy::Route => tr(locale, "Routed", "网关路由"),
        RequestStrategy::Keep => tr(locale, "Direct", "保持原路由"),
        RequestStrategy::Passthrough => tr(locale, "Passthrough", "透传"),
        RequestStrategy::Bypass => tr(locale, "Bypass", "直连绕过"),
    }
}

/// Primary `Resources` surface (Providers & Accounts / Models & Routing / Usage & Traffic).
/// Anti-AI UI: flat Master-Detail layout, hairline dividers, plain-text statuses, zero row-level Remove buttons.
pub fn render_resources_view(
    app_state: &Entity<AppState>,
    inputs: WorkspaceViewInputs<'_>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_tab = store.resources_tab;
    let live_gw = store.http_client.gateway_config();
    let gw_disconnected = live_gw.is_none();
    let live_providers = store.live_providers.clone();
    let selected_pid = store.selected_provider_id.clone();
    let test_results = store.provider_test_results.clone();
    let live_catalog = store.live_model_catalog.clone();
    let live_rules = store.live_rules.clone();
    let dry_run_res = store.live_dry_run_result.clone();
    let dry_run_err = store.live_dry_run_error.clone();
    let live_usage = store.live_usage_report.clone();
    let live_requests = store.live_recent_requests.clone();
    let selected_req_id = store.selected_request_id.clone();

    let selected_provider = selected_pid
        .as_deref()
        .and_then(|id| live_providers.iter().find(|p| p.id == id))
        .cloned();
    let selected_request = selected_req_id
        .as_deref()
        .and_then(|id| live_requests.iter().find(|r| r.id == id))
        .cloned();
    let has_right_inspector = (active_tab == ResourcesTab::Providers && selected_provider.is_some())
        || (active_tab == ResourcesTab::Usage && selected_request.is_some());
    let (compact_pad_x, inspector_w, _) =
        responsive_master_detail_metrics(window, store.sidebar_open);
    let vp_w = f32::from(window.viewport_size().width);
    let main_pad_x = if vp_w < 1050.0 {
        compact_pad_x
    } else if has_right_inspector {
        px(28.0)
    } else {
        px(40.0)
    };

    let st_nav = app_state.clone();
    let st_dry_run = app_state.clone();
    let st_usage_refresh = app_state.clone();
    let st_route_start_gw = app_state.clone();
    let st_usage_start_gw = app_state.clone();

    let key_in = inputs.provider_key.clone();
    let _ = &inputs.oauth_code;
    let dry_in = inputs.dry_run_model.clone();

    let subnav_items: Vec<(ResourcesTab, &'static str)> = ResourcesTab::ALL
        .into_iter()
        .map(|tab| (tab, tab.label_for(locale)))
        .collect();

    h_flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .items_stretch()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .px(main_pad_x)
                .py_8()
                .overflow_y_scrollbar()
                .id("resources-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_w(px(940.0))
                        .mx_auto()
                        .pb_16()
                        .gap_6()
                        .child(render_page_subtabs(
                            t(locale, UiText::ModeResources),
                            &subnav_items,
                            active_tab,
                            palette,
                            move |tab, cx| {
                                st_nav.update(cx, |s, cx| {
                                    s.store.resources_tab = tab;
                                    if s.store.http_client.gateway_config().is_some() {
                                        s.refresh_gateway_providers(cx);
                                        s.refresh_gateway_control(cx);
                                    }
                                    cx.notify();
                                });
                            },
                        ))
                        .child(match active_tab {
                            ResourcesTab::Providers => {
                                render_providers_tab(app_state, &inputs, palette, cx)
                            }
                            ResourcesTab::Routing => {
                                let dry_in_run = dry_in.clone();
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
                                                        tr(locale, "Routing", "路由"),
                                                        Some(if gw_disconnected {
                                                            tr(
                                                                locale,
                                                                "qioqiod is offline. Connect the local gateway to test or toggle routing rules.",
                                                                "qioqiod 未连接。启动本地后台服务后可预演与管理路由规则。",
                                                            )
                                                        } else {
                                                            t(locale, UiText::RoutingSub)
                                                        }),
                                                        palette,
                                                    )),
                                            )
                                            .when(gw_disconnected, |row| {
                                                row.child(
                                                    action_button(
                                                        "res-routing-start-daemon",
                                                        t(locale, UiText::ProvidersStartDaemon),
                                                        ControlTone::Primary,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        st_route_start_gw.update(cx, |s, cx| {
                                                            s.start_or_connect_qioqiod(cx);
                                                        });
                                                    }),
                                                )
                                            }),
                                    )
                                    // Live Route Dry-Run tester (POST /api/rules/dry-run)
                                    .child(
                                        settings_group_card(palette)
                                            .py_3p5()
                                            .gap_2p5()
                                            .child(
                                                div()
                                                    .text_size(palette.fs(12.5))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(tr(locale, "Route Dry-Run", "路由预演测试")),
                                            )
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex_wrap()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(140.0))
                                                            .max_w(px(280.0))
                                                            .child(with_input_edit_context_menu(
                                                                Input::new(&dry_in)
                                                                    .small()
                                                                    .disabled(gw_disconnected),
                                                                &dry_in,
                                                                app_state,
                                                            )),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "res-dry-run-btn",
                                                            tr(locale, "Test Route", "测试路由"),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .disabled(gw_disconnected)
                                                        .on_click(move |_, _, cx| {
                                                                let raw = dry_in_run.read(cx).value().to_string();
                                                                let target = if raw.trim().is_empty() {
                                                                    "api.anthropic.com".to_owned()
                                                                } else {
                                                                    raw.trim().to_owned()
                                                                };
                                                                st_dry_run.update(cx, |s, cx| {
                                                                    s.run_gateway_dry_run(target, cx);
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .when(gw_disconnected, |col| {
                                                col.child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            locale,
                                                            "Requires an active qioqiod connection.",
                                                            "需先启动并连接 qioqiod 才能执行路由预演。",
                                                        )),
                                                )
                                            })
                                            .children(dry_run_err.map(|err| {
                                                div()
                                                    .text_size(palette.fs(12.0))
                                                    .text_color(palette.danger)
                                                    .child(err)
                                            }))
                                            .when_some(dry_run_res, |col, dec| {
                                                let rule_lbl = dec
                                                    .rule_name
                                                    .or(dec.selected_rule_id)
                                                    .unwrap_or_else(|| {
                                                        tr(locale, "default", "默认").into()
                                                    });
                                                let target_lbl = dec
                                                    .provider
                                                    .unwrap_or_else(|| {
                                                        tr(locale, "direct", "直连").into()
                                                    });
                                                let model_lbl = dec
                                                    .actual_model
                                                    .or(dec.original_model)
                                                    .unwrap_or_else(|| {
                                                        tr(locale, "unchanged", "未重写").into()
                                                    });
                                                col.child(
                                                    div()
                                                        .text_size(palette.fs(12.0))
                                                        .text_color(palette.text_secondary)
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "决策: {} · 规则: {} · 目标: {} ({}) — {}",
                                                                dec.decision,
                                                                rule_lbl,
                                                                target_lbl,
                                                                model_lbl,
                                                                dec.reason
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Decision: {} · Rule: {} · Target: {} ({}) — {}",
                                                                dec.decision,
                                                                rule_lbl,
                                                                target_lbl,
                                                                model_lbl,
                                                                dec.reason
                                                            ),
                                                        }),
                                                )
                                            }),
                                    )
                                    // Ordered Routing Rules
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(if gw_disconnected && live_rules.is_empty() {
                                                        tr(locale, "Routing Rules", "路由规则").to_owned()
                                                    } else {
                                                        match locale {
                                                            Locale::ZhCn => {
                                                                format!("路由规则 ({})", live_rules.len())
                                                            }
                                                            Locale::EnUs => {
                                                                format!("Routing Rules ({})", live_rules.len())
                                                            }
                                                        }
                                                    }),
                                            )
                                            .when(live_rules.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(13.0))
                                                        .text_color(palette.text_muted)
                                                        .child(if gw_disconnected {
                                                            tr(
                                                                locale,
                                                                "qioqiod is offline. Start the local service to load live routing rules.",
                                                                "qioqiod 未连接。启动本地后台服务后将加载实时路由规则。",
                                                            )
                                                        } else {
                                                            tr(
                                                                locale,
                                                                "No custom routing rules configured; requests follow the default route.",
                                                                "当前暂无自定义路由规则，请求将按默认策略路由。",
                                                            )
                                                        }),
                                                )
                                            })
                                            .children(live_rules.into_iter().map(|rule| {
                                                let rid = rule.id.clone();
                                                let rid_ctx = rule.id.clone();
                                                let is_default = rule.id == "default";
                                                let enabled = rule.enabled;
                                                let st_toggle = app_state.clone();
                                                let st_ctx = app_state.clone();
                                                h_flex()
                                                    .id(ElementId::Name(
                                                        format!("res-rule-row-{}", rule.id).into(),
                                                    ))
                                                    .py_3()
                                                    .justify_between()
                                                    .items_center()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        v_flex()
                                                            .gap_0p5()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(13.5))
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(rule.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(12.0))
                                                                    .text_color(palette.text_muted)
                                                                    .child(match locale {
                                                                        Locale::ZhCn => format!(
                                                                            "{} · {} 次命中 (24h)",
                                                                            rule.id, rule.hits24h
                                                                        ),
                                                                        Locale::EnUs => format!(
                                                                            "{} · {} hits (24h)",
                                                                            rule.id, rule.hits24h
                                                                        ),
                                                                    }),
                                                            ),
                                                    )
                                                    .child(
                                                        Switch::new(ElementId::Name(
                                                            format!("res-rule-{}", rule.id).into(),
                                                        ))
                                                        .checked(enabled)
                                                        .disabled(is_default)
                                                        .on_change(move |v, _, cx| {
                                                            if is_default {
                                                                return;
                                                            }
                                                            let id = rid.clone();
                                                            let next = *v;
                                                            st_toggle.update(cx, |s, cx| {
                                                                s.toggle_gateway_rule(id, next, cx);
                                                            });
                                                        }),
                                                    )
                                                    .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                                                        cx.stop_propagation();
                                                        let st_t = st_ctx.clone();
                                                        let st_d = st_ctx.clone();
                                                        let id_t = rid_ctx.clone();
                                                        let id_c = rid_ctx.clone();
                                                        let id_d = rid_ctx.clone();
                                                        let menu = ContextMenuBuilder::new(format!(
                                                            "gw-rule-{id_t}"
                                                        ))
                                                        .item_full(
                                                            "rule-toggle",
                                                            if enabled {
                                                                tr(locale, "Disable", "停用")
                                                            } else {
                                                                tr(locale, "Enable", "启用")
                                                            },
                                                            Some(LucideIcon::Check),
                                                            None,
                                                            ContextMenuTone::Default,
                                                            is_default,
                                                            false,
                                                            move |_, cx| {
                                                                let id = id_t.clone();
                                                                st_t.update(cx, |s, cx| {
                                                                    s.toggle_gateway_rule(
                                                                        id, !enabled, cx,
                                                                    );
                                                                });
                                                            },
                                                        )
                                                        .item(
                                                            "rule-copy-id",
                                                            tr(locale, "Copy ID", "复制 ID"),
                                                            Some(LucideIcon::Copy),
                                                            move |_, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        id_c.clone(),
                                                                    ),
                                                                );
                                                            },
                                                        )
                                                        .when(!is_default, |m| {
                                                            m.separator().danger_item(
                                                                "rule-delete",
                                                                tr(locale, "Delete", "删除"),
                                                                Some(LucideIcon::Trash),
                                                                move |_, cx| {
                                                                    let id = id_d.clone();
                                                                    st_d.update(cx, |s, cx| {
                                                                        s.delete_gateway_rule(
                                                                            id, cx,
                                                                        );
                                                                    });
                                                                },
                                                            )
                                                        });
                                                        open_context_menu(
                                                            &st_ctx,
                                                            ev.position,
                                                            menu,
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                            })),
                                    )
                                    // Canonical Model Catalog (from GET /api/models/catalog)
                                    .when(!live_catalog.is_empty(), |col| {
                                        let catalog_total = live_catalog.len();
                                        let catalog_overflow = catalog_total.saturating_sub(20);
                                        col.child(
                                            v_flex()
                                                .pt_2()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .pb_1()
                                                        .text_size(palette.fs(13.0))
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "网关模型目录 ({catalog_total})"
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Gateway Model Catalog ({catalog_total})"
                                                            ),
                                                        }),
                                                )
                                                .children(live_catalog.into_iter().take(20).map(|m| {
                                                    let title = if m.label.trim().is_empty() {
                                                        m.id.clone()
                                                    } else {
                                                        m.label.clone()
                                                    };
                                                    let provs = if m.providers.is_empty() {
                                                        tr(locale, "unassigned", "未分配")
                                                            .to_owned()
                                                    } else {
                                                        m.providers.join(", ")
                                                    };
                                                    let ctx = if m.context.trim().is_empty() {
                                                        tr(
                                                            locale,
                                                            "context unreported",
                                                            "未上报上下文长度",
                                                        )
                                                        .to_owned()
                                                    } else {
                                                        m.context.clone()
                                                    };
                                                    h_flex()
                                                        .py_2p5()
                                                        .justify_between()
                                                        .items_center()
                                                        .border_t_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.0))
                                                                .text_color(palette.text_primary)
                                                                .child(title),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(format!("{provs} · {ctx}")),
                                                        )
                                                }))
                                                .when(catalog_overflow > 0, |list| {
                                                    list.child(
                                                        div()
                                                            .py_2()
                                                            .border_t_1()
                                                            .border_color(palette.border_subtle)
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(palette.text_muted)
                                                            .child(match locale {
                                                                Locale::ZhCn => {
                                                                    format!("另有 {catalog_overflow} 个模型未展开")
                                                                }
                                                                Locale::EnUs => {
                                                                    format!("+{catalog_overflow} more models")
                                                                }
                                                            }),
                                                    )
                                                }),
                                        )
                                    })
                                    .into_any_element()
                            }
                            ResourcesTab::Usage => {
                                let usage_loaded = live_usage.is_some();
                                let (reqs_s, tin_s, tout_s, errs_s) = match &live_usage {
                                    Some(r) => (
                                        format_kpi_count(r.buckets.iter().map(|b| b.requests).sum()),
                                        format_kpi_count(r.buckets.iter().map(|b| b.tokens_in).sum()),
                                        format_kpi_count(r.buckets.iter().map(|b| b.tokens_out).sum()),
                                        format_kpi_count(r.buckets.iter().map(|b| b.errors).sum()),
                                    ),
                                    None => ("—".into(), "—".into(), "—".into(), "—".into()),
                                };
                                let coverage = if gw_disconnected && !usage_loaded {
                                    tr(
                                        locale,
                                        "qioqiod is offline; usage telemetry is unavailable until connected.",
                                        "qioqiod 未连接，启动本地后台服务后可查看实时用量遥测。",
                                    )
                                    .to_owned()
                                } else {
                                    live_usage
                                        .as_ref()
                                        .and_then(|r| r.coverage.as_ref())
                                        .map(|c| match locale {
                                            Locale::ZhCn => format!(
                                                "已计费 {} / {} 次请求（未公布定价的模型不估算费用）。",
                                                c.priced_requests, c.total_requests
                                            ),
                                            Locale::EnUs => format!(
                                                "Priced {} of {} requests (unpriced calls are never fabricated).",
                                                c.priced_requests, c.total_requests
                                            ),
                                        })
                                        .unwrap_or_else(|| {
                                            tr(
                                                locale,
                                                "Live Gateway usage telemetry. Unknown prices remain unreported.",
                                                "实时网关用量遥测，未公布定价的模型不估算费用。",
                                            )
                                            .to_owned()
                                        })
                                };
                                let total_recent = live_requests.len();
                                let mut prov_counts: std::collections::BTreeMap<String, usize> =
                                    std::collections::BTreeMap::new();
                                for req in &live_requests {
                                    let p = if req.provider.trim().is_empty() {
                                        tr(locale, "Direct", "直连").to_owned()
                                    } else {
                                        req.provider.clone()
                                    };
                                    *prov_counts.entry(p).or_default() += 1;
                                }
                                let max_prov_hits = prov_counts.values().copied().max().unwrap_or(1).max(1);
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
                                                        tr(locale, "Usage", "用量"),
                                                        Some(&coverage),
                                                        palette,
                                                    )),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .gap_2()
                                                    .when(gw_disconnected, |row| {
                                                        row.child(
                                                            action_button(
                                                                "res-usage-start-daemon",
                                                                t(locale, UiText::ProvidersStartDaemon),
                                                                ControlTone::Primary,
                                                                ControlSize::Default,
                                                                palette,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                st_usage_start_gw.update(cx, |s, cx| {
                                                                    s.start_or_connect_qioqiod(cx);
                                                                });
                                                            }),
                                                        )
                                                    })
                                                    .child(
                                                        action_button(
                                                            "res-usage-refresh",
                                                            t(locale, UiText::ProvidersRefresh),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                                st_usage_refresh.update(cx, |s, cx| {
                                                                    s.refresh_gateway_providers(cx);
                                                                });
                                                            }),
                                                    ),
                                            ),
                                    )
                                    // 4 KPI Summary Columns (honest "—" when telemetry not loaded)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_3()
                                            .child(metric_col(t(locale, UiText::UsageRequests), &reqs_s, palette))
                                            .child(metric_col(t(locale, UiText::UsageInputTokens), &tin_s, palette))
                                            .child(metric_col(t(locale, UiText::UsageOutputTokens), &tout_s, palette))
                                            .child(metric_col(t(locale, UiText::UsageErrors), &errs_s, palette)),
                                    )
                                    // Proportional provider bar breakdown (when telemetry exists)
                                    .when(!prov_counts.is_empty(), |col| {
                                        col.child(
                                            settings_group_card(palette)
                                                .py_3()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "按供应商分布（统计范围：最近 {total_recent} 条请求）"
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Provider share (last {total_recent} requests)"
                                                            ),
                                                        }),
                                                )
                                                .children(prov_counts.into_iter().take(6).map(|(prov, cnt)| {
                                                    let pct = ((cnt as f32 / max_prov_hits as f32) * 100.0).clamp(8.0, 100.0);
                                                    h_flex()
                                                        .gap_3()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .w(px(140.0))
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(palette.text_secondary)
                                                                .truncate()
                                                                .child(prov),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .h(px(7.0))
                                                                .rounded_full()
                                                                .bg(palette.bg_surface_elevated)
                                                                .overflow_hidden()
                                                                .child(
                                                                    div()
                                                                        .h_full()
                                                                        .w(gpui_kit::relative(pct / 100.0))
                                                                        .rounded_full()
                                                                        .bg(palette.accent),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(40.0))
                                                                .text_right()
                                                                .text_size(palette.fonts.micro)
                                                                .text_color(palette.text_muted)
                                                                .child(format!("{cnt}")),
                                                        )
                                                })),
                                        )
                                    })
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(if gw_disconnected && live_requests.is_empty() {
                                                        t(locale, UiText::UsageRecentRequests).to_owned()
                                                    } else {
                                                        format!(
                                                            "{} ({})",
                                                            t(locale, UiText::UsageRecentRequests),
                                                            live_requests.len()
                                                        )
                                                    }),
                                            )
                                            .when(live_requests.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(if gw_disconnected {
                                                            tr(
                                                                locale,
                                                                "qioqiod is offline. Start the local service to inspect recent gateway traffic.",
                                                                "qioqiod 未连接。启动本地后台服务后将显示近期网关请求记录。",
                                                            )
                                                        } else {
                                                            t(locale, UiText::UsageEmpty)
                                                        }),
                                                )
                                            })
                                            .children(live_requests.iter().map(|req| {
                                                let rid = req.id.clone();
                                                let is_sel = selected_req_id.as_deref() == Some(req.id.as_str());
                                                let st_sel = app_state.clone();
                                                let model = req
                                                    .actual_model
                                                    .as_deref()
                                                    .or(req.original_model.as_deref())
                                                    .unwrap_or(tr(locale, "Unknown", "未知"));
                                                let prov = if req.provider.trim().is_empty() {
                                                    tr(locale, "Direct", "直连")
                                                } else {
                                                    req.provider.as_str()
                                                };
                                                let status = request_status_label(req.status, locale);
                                                let lat = req
                                                    .latency
                                                    .map(|ms| format!("{:.0} ms", ms))
                                                    .unwrap_or_else(|| "—".into());
                                                h_flex()
                                                    .id(ElementId::Name(format!("res-req-{}", req.id).into()))
                                                    .cursor_pointer()
                                                    .px_2()
                                                    .py_2p5()
                                                    .rounded_md()
                                                    .justify_between()
                                                    .items_center()
                                                    .bg(if is_sel {
                                                        palette.bg_row_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| {
                                                        if is_sel {
                                                            s
                                                        } else {
                                                            s.bg(palette.bg_row_hover)
                                                        }
                                                    })
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .on_click(move |_, _, cx| {
                                                        let id = rid.clone();
                                                        st_sel.update(cx, |s, cx| {
                                                            s.store.selected_request_id = Some(id);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(palette.fs(13.0))
                                                            .text_color(palette.text_primary)
                                                            .child(format!("{model} · {prov}")),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_muted)
                                                            .child(format!("{status} · {lat}")),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                        }),
                ),
        )
        // Right Provider Inspector (Master-Detail; only when a provider is selected on Providers tab)
        .when(active_tab == ResourcesTab::Providers, |row| {
            row.when_some(selected_provider, |row, prov| {
                let test_res = test_results.get(&prov.id).cloned();
                let key_has_input = !key_in.read(cx).value().trim().is_empty();
                row.child(render_provider_inspector(
                    app_state,
                    prov,
                    &inputs,
                    &key_in,
                    key_has_input,
                    gw_disconnected,
                    test_res,
                    inspector_w,
                    locale,
                    palette,
                    window,
                    cx,
                ))
            })
        })
        // Right Request Detail Inspector (when a request row is clicked on Usage tab)
        .when(active_tab == ResourcesTab::Usage, |row| {
            row.when_some(selected_request, |row, req| {
                let st_close = app_state.clone();
                row.child(
                    crate::ui::controls::round_window_bottom_corners(
                        v_flex()
                            .w(inspector_w)
                            .h_full()
                            .min_h_0()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .bg(palette.bg_sidebar)
                            .border_l_1()
                            .border_color(palette.border_subtle),
                        false,
                        true,
                        window,
                        cx,
                    )
                        .child(
                            h_flex()
                                .h(px(44.0))
                                .px_4()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_size(palette.fs(13.0))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Request Detail", "请求详情")),
                                )
                                .child(
                                    icon_button(
                                        "res-req-close",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                            st_close.update(cx, |s, cx| {
                                                s.store.selected_request_id = None;
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .p_4()
                                .gap_3()
                                .overflow_y_scrollbar()
                                .id("res-req-insp-scroll")
                                .child(detail_kv(
                                    tr(locale, "Request ID", "请求 ID"),
                                    &req.id,
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Model", "模型"),
                                    req.actual_model
                                        .as_deref()
                                        .or(req.original_model.as_deref())
                                        .unwrap_or(tr(locale, "Unknown", "未知")),
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Provider", "供应商"),
                                    if req.provider.trim().is_empty() {
                                        tr(locale, "Direct", "直连")
                                    } else {
                                        req.provider.as_str()
                                    },
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Strategy", "路由策略"),
                                    request_strategy_label(req.strategy, locale),
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Status", "状态"),
                                    request_status_label(req.status, locale),
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Latency", "延迟"),
                                    &req.latency
                                        .map(|ms| format!("{:.0} ms", ms))
                                        .unwrap_or_else(|| "—".into()),
                                    palette,
                                )),
                        ),
                )
            })
        })
}

