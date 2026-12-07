use super::*;

pub(super) fn render_provider_inspector(
    app_state: &Entity<AppState>,
    prov: GatewayProviderSummary,
    key_input: &Entity<InputState>,
    test_res: Option<qioqio_contract::api::ProviderTestResult>,
    locale: Locale,
    palette: &T3Palette,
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

    v_flex()
        .w(px(360.0))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(palette.bg_sidebar)
        .border_l_1()
        .border_color(palette.border_subtle)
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
                        .child(prov.display_name().to_owned()),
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
                .p_4()
                .gap_4()
                .overflow_y_scrollbar()
                .id("prov-insp-scroll")
                // Identity & Enabled switch
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(12.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Enabled", "已启用")),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "{} · {}",
                                            friendly_protocol(&prov.protocol, locale),
                                            prov.id
                                        )),
                                ),
                        )
                        .child(
                            Switch::new(ElementId::Name(format!("prov-en-{}", prov.id).into()))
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
                .child(detail_kv(
                    tr(locale, "Endpoint URL", "端点地址"),
                    &prov.base_url,
                    palette,
                ))
                // Credentials (OS Keychain)
                .child(
                    v_flex()
                        .pt_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "API Key (OS Keychain)",
                                    "API 密钥（系统密钥链）",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.5))
                                .text_color(palette.text_muted)
                                .child(if prov.key_stored {
                                    tr(
                                        locale,
                                        "Key stored in OS Keychain. Never echoed or saved to TOML.",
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
                                        "No API key stored yet. Paste a key to store directly in OS Keychain.",
                                        "尚未保存 API 密钥，粘贴密钥后将直接存入系统密钥链。",
                                    )
                                }),
                        )
                        .child(Input::new(key_input).small())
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
                // Live Connection Test & Model Discovery
                .child(
                    v_flex()
                        .pt_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Connectivity & Models", "连通性与模型")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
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
                            let msg = if res.ok {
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
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(if res.ok {
                                        palette.success
                                    } else {
                                        palette.danger
                                    })
                                    .child(msg),
                            )
                        })
                        .when(!discovered.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.5))
                                            .text_color(palette.text_muted)
                                            .child(match locale {
                                                Locale::ZhCn => {
                                                    format!("已发现模型 ({})", discovered.len())
                                                }
                                                Locale::EnUs => format!(
                                                    "Discovered models ({})",
                                                    discovered.len()
                                                ),
                                            }),
                                    )
                                    .children(discovered.into_iter().take(8).map(|m| {
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_secondary)
                                            .child(m)
                                    })),
                            )
                        }),
                )
                // Danger zone: opens DeleteConfirmModal
                .child(
                    h_flex()
                        .pt_3()
                        .gap_2()
                        .items_center()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            action_button(
                                "prov-insp-rm-arm",
                                tr(locale, "Remove Provider…", "移除供应商…"),
                                ControlTone::Danger,
                                ControlSize::Default,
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
