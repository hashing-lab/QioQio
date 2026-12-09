use super::*;

pub(super) fn render_provider_inspector(
    app_state: &Entity<AppState>,
    prov: GatewayProviderSummary,
    key_input: &Entity<InputState>,
    test_res: Option<qioqio_contract::api::ProviderTestResult>,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let pid_close = app_state.clone();
    let pid_toggle = prov.id.clone();
    let st_toggle = app_state.clone();
    let pid_save_key = prov.id.clone();
    let st_save_key = app_state.clone();
    let key_in_save = key_input.clone();
    let pid_clear_key = prov.id.clone();
    let st_clear_key = app_state.clone();
    let pid_test = prov.id.clone();
    let st_test = app_state.clone();
    let pid_disc = prov.id.clone();
    let st_disc = app_state.clone();
    let pid_arm_rm = prov.id.clone();
    let pname_arm_rm = prov.display_name().to_owned();
    let st_arm_rm = app_state.clone();

    let discovered: Vec<String> = test_res
        .as_ref()
        .and_then(|r| r.discovered_models.clone())
        .or_else(|| prov.discovered_models.clone())
        .unwrap_or_default();
    let copy_url = prov.base_url.clone();
    let st_copy_url = app_state.clone();
    let (key_badge_bg, key_badge_fg, key_badge_label) = if prov.key_stored {
        (
            palette.success_soft,
            palette.success,
            tr(locale, "Stored", "已存密钥链"),
        )
    } else if prov.is_local() {
        (
            palette.bg_sidebar,
            palette.text_muted,
            tr(locale, "Optional", "可选"),
        )
    } else {
        (
            palette.warning_soft,
            palette.warning,
            tr(locale, "Missing", "未配置"),
        )
    };

    v_flex()
        .w(px(368.0))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(palette.bg_sidebar)
        .border_l_1()
        .border_color(palette.border_subtle)
        // Refined Inspector Header with brand badge
        .child(
            h_flex()
                .px_4()
                .py_3()
                .gap_2p5()
                .items_center()
                .justify_between()
                .bg(palette.bg_surface)
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .flex_1()
                        .min_w_0()
                        .child(provider_monogram_badge(&prov, palette))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(prov.display_name().to_owned()),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(format!(
                                            "{} · {}",
                                            friendly_protocol(&prov.protocol, locale),
                                            prov.id
                                        )),
                                ),
                        ),
                )
                .child(
                    icon_button(
                        "prov-insp-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        pid_close.update(cx, |s, cx| {
                            s.store.selected_provider_id = None;
                            s.store.provider_confirm_remove_id = None;
                            cx.notify();
                        });
                    }),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .p_3p5()
                .gap_3()
                .overflow_y_scrollbar()
                .id("prov-insp-scroll")
                // Card 1: Status & Endpoint
                .child(
                    v_flex()
                        .p_3p5()
                        .gap_3()
                        .rounded_xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    v_flex()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(palette.fs(12.5))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(tr(locale, "Status", "启用状态")),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(if prov.enabled {
                                                    tr(locale, "Active in QioQio Gateway", "已在 QioQio 网关中启用")
                                                } else {
                                                    tr(locale, "Disabled for routing", "已暂停路由")
                                                }),
                                        ),
                                )
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("prov-en-{}", prov.id).into(),
                                    ))
                                    .checked(prov.enabled)
                                    .on_change(move |v, _, cx| {
                                        let id = pid_toggle.clone();
                                        let next = *v;
                                        st_toggle.update(cx, |s, cx| {
                                            s.toggle_gateway_provider(id, next, cx);
                                        });
                                    }),
                                ),
                        )
                        .child(
                            v_flex()
                                .pt_2p5()
                                .gap_1p5()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_muted)
                                                .child(tr(locale, "Endpoint URL", "端点地址")),
                                        )
                                        .child(
                                            icon_button(
                                                "prov-insp-copy-url",
                                                LucideIcon::Copy,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .tooltip(tr(locale, "Copy URL", "复制地址"))
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(
                                                    gpui_kit::ClipboardItem::new_string(
                                                        copy_url.clone(),
                                                    ),
                                                );
                                                st_copy_url.update(cx, |s, cx| {
                                                    s.store.push_toast(
                                                        ToastLevel::Info,
                                                        tr(locale, "Endpoint URL copied", "已复制端点地址"),
                                                        None,
                                                    );
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded_lg()
                                        .bg(palette.bg_sidebar)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_primary)
                                        .child(prov.base_url.clone()),
                                ),
                        ),
                )
                // Card 2: Credentials (OS Keychain)
                .child(
                    v_flex()
                        .p_3p5()
                        .gap_2p5()
                        .rounded_xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(12.5))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "API Key (OS Keychain)",
                                            "API 密钥（系统密钥链）",
                                        )),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(key_badge_bg)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(key_badge_fg)
                                        .child(key_badge_label),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(if prov.key_stored {
                                    tr(
                                        locale,
                                        "Stored securely in OS Keychain. Never written to TOML.",
                                        "密钥已安全保存在系统密钥链中，绝不会回显或写入 TOML 文件。",
                                    )
                                } else if prov.is_local() {
                                    tr(
                                        locale,
                                        "Local endpoint — API key is optional.",
                                        "本地服务端点 — API 密钥可选。",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Paste a key below to store directly in OS Keychain.",
                                        "尚未保存 API 密钥，粘贴密钥后将直接存入系统密钥链。",
                                    )
                                }),
                        )
                        .child(with_input_edit_context_menu(
                            Input::new(key_input).small().mask_toggle(),
                            key_input,
                            app_state,
                        ))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    action_button(
                                        "prov-insp-save-key",
                                        tr(locale, "Save to Keychain", "保存到密钥链"),
                                        ControlTone::Primary,
                                        ControlSize::Default,
                                        palette,
                                    )
                                    .on_click(move |_, window, cx| {
                                        let secret = key_in_save.read(cx).value().to_string();
                                        if secret.trim().is_empty() {
                                            return;
                                        }
                                        key_in_save.update(cx, |i, cx| {
                                            i.set_value("", window, cx);
                                        });
                                        let id = pid_save_key.clone();
                                        st_save_key.update(cx, |s, cx| {
                                            s.put_gateway_provider_key(
                                                id,
                                                secret.trim().to_owned(),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                                .when(prov.key_stored, |row| {
                                    row.child(
                                        action_button(
                                            "prov-insp-clear-key",
                                            tr(locale, "Clear Key", "清除密钥"),
                                            ControlTone::Secondary,
                                            ControlSize::Default,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let id = pid_clear_key.clone();
                                            st_clear_key.update(cx, |s, cx| {
                                                s.delete_gateway_provider_key(id, cx);
                                            });
                                        }),
                                    )
                                }),
                        ),
                )
                // Card 3: Live Connection Test & Discovered Models
                .child(
                    v_flex()
                        .p_3p5()
                        .gap_2p5()
                        .rounded_xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Connectivity & Models", "连通性与模型")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    action_button(
                                        "prov-insp-test",
                                        tr(locale, "Test Connection", "测试连接"),
                                        ControlTone::Secondary,
                                        ControlSize::Default,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = pid_test.clone();
                                        st_test.update(cx, |s, cx| {
                                            s.test_gateway_provider(id, false, cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "prov-insp-discover",
                                        tr(locale, "Discover Models", "探测模型列表"),
                                        ControlTone::Ghost,
                                        ControlSize::Default,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = pid_disc.clone();
                                        st_disc.update(cx, |s, cx| {
                                            s.test_gateway_provider(id, true, cx);
                                        });
                                    }),
                                ),
                        )
                        .when_some(test_res, |col, res| {
                            let is_ok = res.ok;
                            let msg = if is_ok {
                                format!(
                                    "{}{}",
                                    tr(locale, "Reachable", "连接正常"),
                                    res.latency_ms
                                        .map(|ms| format!(" · {:.0} ms", ms))
                                        .unwrap_or_default()
                                )
                            } else {
                                res.error.unwrap_or_else(|| {
                                    tr(locale, "Connection check failed", "连接检测失败").into()
                                })
                            };
                            col.child(
                                h_flex()
                                    .px_2p5()
                                    .py_2()
                                    .gap_2()
                                    .items_center()
                                    .rounded_lg()
                                    .bg(if is_ok {
                                        palette.success_soft
                                    } else {
                                        palette.danger_soft
                                    })
                                    .border_1()
                                    .border_color(if is_ok {
                                        palette.success.opacity(0.32)
                                    } else {
                                        palette.danger.opacity(0.32)
                                    })
                                    .child(
                                        Icon::new(if is_ok {
                                            LucideIcon::Check
                                        } else {
                                            LucideIcon::CircleAlert
                                        })
                                        .size(palette.icon(13.5))
                                        .text_color(if is_ok {
                                            palette.success
                                        } else {
                                            palette.danger
                                        }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(palette.fonts.xs)
                                            .text_color(if is_ok {
                                                palette.success
                                            } else {
                                                palette.danger
                                            })
                                            .child(msg),
                                    ),
                            )
                        })
                        .when(!discovered.is_empty(), |col| {
                            let total_disc = discovered.len();
                            let shown_models: Vec<String> =
                                discovered.into_iter().take(12).collect();
                            let overflow = total_disc.saturating_sub(shown_models.len());
                            col.child(
                                v_flex()
                                    .pt_2()
                                    .gap_2()
                                    .border_t_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(match locale {
                                                Locale::ZhCn => {
                                                    format!("已发现模型 ({total_disc})")
                                                }
                                                Locale::EnUs => {
                                                    format!("Discovered models ({total_disc})")
                                                }
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .children(shown_models.into_iter().map(|m| {
                                                div()
                                                    .px_2()
                                                    .py(px(2.0))
                                                    .rounded_md()
                                                    .bg(palette.bg_sidebar)
                                                    .border_1()
                                                    .border_color(palette.border_subtle)
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_secondary)
                                                    .child(m)
                                            }))
                                            .when(overflow > 0, |row| {
                                                row.child(
                                                    div()
                                                        .px_2()
                                                        .py(px(2.0))
                                                        .rounded_md()
                                                        .bg(palette.bg_sidebar)
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(format!("+{overflow}")),
                                                )
                                            }),
                                    ),
                            )
                        }),
                )
                // Card 4: Danger zone
                .child(
                    h_flex()
                        .px_3p5()
                        .py_2p5()
                        .items_center()
                        .justify_between()
                        .rounded_xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Delete this provider", "删除该供应商配置")),
                        )
                        .child(
                            action_button(
                                "prov-insp-rm-arm",
                                tr(locale, "Remove…", "移除…"),
                                ControlTone::Danger,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let id = pid_arm_rm.clone();
                                let name = pname_arm_rm.clone();
                                st_arm_rm.update(cx, |s, cx| {
                                    s.store.delete_confirm_modal =
                                        Some(DeleteConfirmTarget::Provider { id, name });
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
}
