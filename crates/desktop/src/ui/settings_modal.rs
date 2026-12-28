use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{UiDensity, catalog_models};
use crate::i18n::{Locale, tr};
use crate::infra::http_client::CreateGatewayProviderRequest;
use crate::state::{AppState, SettingsTab};
use crate::theme::{DesktopPalette, apply_desktop_theme};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, numeric_stepper_with_reset,
};

pub fn render_settings_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.settings_tab;
    let locale = store.active_locale();
    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_save = app_state.clone();

    div()
        .id("settings-backdrop")
        .absolute()
        .inset_0()
        .bg(palette.modal_scrim())
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, _, cx| {
            st_bg.update(cx, |s, cx| {
                s.store.settings_open = false;
                cx.notify();
            });
        })
        .child(crate::ui::motion::animate_modal_card(
            v_flex()
                .id("settings-dialog")
                .w(px(720.0))
                .h(px(490.0))
                .rounded_xl()
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .on_click(|_, _, _| {})
                // Modal Header
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(LucideIcon::Settings)
                                        .size(palette.icon(15.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Settings · QioQio Desktop",
                                            "设置 · QioQio Desktop",
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    action_button(
                                        "set-save-toml",
                                        tr(locale, "Save TOML", "保存 TOML"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_save.update(cx, |s, cx| {
                                            s.store.save_config();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    icon_button(
                                        "set-close",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_close.update(cx, |s, cx| {
                                            s.store.settings_open = false;
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Body: Left nav + Right content
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_stretch()
                        .overflow_hidden()
                        .child(
                            v_flex()
                                .w(px(176.0))
                                .h_full()
                                .flex_shrink_0()
                                .p_2()
                                .gap_1()
                                .bg(palette.bg_sidebar)
                                .border_r_1()
                                .border_color(palette.border)
                                .children(SettingsTab::ALL.into_iter().map(|tab| {
                                    let sel = tab == active_tab;
                                    let st = app_state.clone();
                                    div()
                                        .id(ElementId::Name(format!("set-tab-{tab:?}").into()))
                                        .cursor_pointer()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded_md()
                                        .text_size(palette.fonts.xs)
                                        .bg(if sel {
                                            palette.bg_row_active
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .text_color(if sel {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        })
                                        .on_click(move |_, _, cx| {
                                            st.update(cx, |s, cx| {
                                                s.store.settings_tab = tab;
                                                cx.notify();
                                            });
                                        })
                                        .child(tab.label_for(locale))
                                })),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .h_full()
                                .p_4()
                                .gap_3()
                                .overflow_y_scrollbar()
                                .id("settings-content-scroll")
                                .child(render_settings_tab_body(
                                    app_state, active_tab, palette, window, cx,
                                )),
                        ),
                ),
            "anim-settings-modal-card",
        ))
}

fn render_settings_tab_body(
    app_state: &Entity<AppState>,
    tab: SettingsTab,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();

    match tab {
        SettingsTab::General => {
            let st_dev = app_state.clone();
            let st_mem = app_state.clone();
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(
                            locale,
                            "General Workspace Preferences",
                            "通用工作区偏好",
                        )),
                )
                .child(
                    Switch::new("set-dev-start")
                        .checked(cfg.dev_panel_open_on_start)
                        .label(tr(
                            locale,
                            "Open Developer Panel on startup",
                            "启动时自动打开开发者面板",
                        ))
                        .on_change(move |v, _, cx| {
                            let val = *v;
                            st_dev.update(cx, |s, cx| {
                                s.store.config.dev_panel_open_on_start = val;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Switch::new("set-mem-db")
                        .checked(cfg.use_in_memory_db)
                        .label(tr(
                            locale,
                            "Prefer ephemeral in-memory SQLite on next launch",
                            "下次启动时优先使用临时内存 SQLite 数据库",
                        ))
                        .on_change(move |v, _, cx| {
                            let val = *v;
                            st_mem.update(cx, |s, cx| {
                                s.store.config.use_in_memory_db = val;
                                cx.notify();
                            });
                        }),
                )
                .when(crate::ui::shortcut_hints::ShortcutHints::for_window(window).primary(), |body| {
                    use crate::ui::shortcut_hints::ShortcutHints;
                    let bindings = [
                        ("B", tr(locale, "Sidebar", "侧边栏")),
                        ("D", tr(locale, "Diff", "变更")),
                        ("J", tr(locale, "Terminal", "终端")),
                        ("K", tr(locale, "Palette", "命令面板")),
                        ("N", tr(locale, "New Thread", "新建对话")),
                    ];
                    body.child(
                        v_flex()
                            .pt_2()
                            .gap_1()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(locale, "Keyboard Shortcuts:", "快捷键："))
                            .children(bindings.into_iter().map(|(key, label)| {
                                format!("{} {label}", ShortcutHints::primary_label(key))
                            })),
                    )
                })
                .into_any_element()
        }
        SettingsTab::Appearance => {
            let st_theme = app_state.clone();
            let st_density = app_state.clone();
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Appearance & Theme", "外观与主题")),
                )
                .child(
                    Switch::new("set-dark")
                        .checked(cfg.theme_mode.resolve_dark(false))
                        .label(tr(
                            locale,
                            "Dark Theme (QioQio Midnight)",
                            "深色主题（QioQio Midnight）",
                        ))
                        .on_change(move |_, _, cx| {
                            let next = st_theme.update(cx, |s, cx| {
                                s.store.toggle_theme();
                                let m = s.store.config.theme_mode;
                                cx.notify();
                                m
                            });
                            apply_desktop_theme(next, cx);
                        }),
                )
                .child(
                    Switch::new("set-compact")
                        .checked(cfg.density == UiDensity::Compact)
                        .label(tr(locale, "Compact Thread Rows", "紧凑对话行距"))
                        .on_change(move |_, _, cx| {
                            st_density.update(cx, |s, cx| {
                                s.store.toggle_density();
                                cx.notify();
                            });
                        }),
                )
                .child({
                    let current_font = cfg.clamped_ui_font_size();
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(match locale {
                                    Locale::ZhCn => {
                                        format!("界面字号 ({current_font:.1}px)")
                                    }
                                    Locale::EnUs => {
                                        format!("Interface Font Size ({current_font:.1}px)")
                                    }
                                }),
                        )
                        .child({
                            let can_dec = current_font > crate::infra::config::UI_FONT_SIZE_MIN + 0.01;
                            let can_inc = current_font < crate::infra::config::UI_FONT_SIZE_MAX - 0.01;
                            let can_reset =
                                (current_font - crate::infra::config::UI_FONT_SIZE_DEFAULT).abs()
                                    > 0.01;
                            let st_dec = app_state.clone();
                            let st_inc = app_state.clone();
                            let st_rst = app_state.clone();
                            numeric_stepper_with_reset(
                                "modal-font",
                                format!("{current_font:.0} px"),
                                can_dec,
                                can_inc,
                                can_reset,
                                crate::ui::controls::format_font_reset_tooltip(
                                    locale,
                                    crate::infra::config::UI_FONT_SIZE_DEFAULT,
                                ),
                                None,
                                palette,
                                move |_, cx| {
                                    st_dec.update(cx, |s, cx| {
                                        let next = (s.store.config.clamped_ui_font_size() - 1.0)
                                            .round()
                                            .clamp(
                                                crate::infra::config::UI_FONT_SIZE_MIN,
                                                crate::infra::config::UI_FONT_SIZE_MAX,
                                            );
                                        s.store.set_ui_font_size(next);
                                        cx.notify();
                                    });
                                },
                                move |_, cx| {
                                    st_inc.update(cx, |s, cx| {
                                        let next = (s.store.config.clamped_ui_font_size() + 1.0)
                                            .round()
                                            .clamp(
                                                crate::infra::config::UI_FONT_SIZE_MIN,
                                                crate::infra::config::UI_FONT_SIZE_MAX,
                                            );
                                        s.store.set_ui_font_size(next);
                                        cx.notify();
                                    });
                                },
                                move |_, cx| {
                                    st_rst.update(cx, |s, cx| {
                                        s.store
                                            .set_ui_font_size(crate::infra::config::UI_FONT_SIZE_DEFAULT);
                                        cx.notify();
                                    });
                                },
                            )
                        })
                })
                .into_any_element()
        }
        SettingsTab::Models => {
            let store = &app_state.read(cx).store;
            let locale = store.active_locale();
            let is_dev_mode = store.is_dev_mode();
            let live_gw = store.http_client.gateway_config();
            let live_providers = store.live_providers.clone();
            let live_subscriptions = store.live_subscriptions.clone();
            let live_catalog = store.live_model_catalog.clone();
            let live_err = store.live_providers_error.clone();
            let live_usage = store.live_usage_report.clone();
            let st_refresh = app_state.clone();
            let st_add_local = app_state.clone();
            let gw_label = live_gw
                .as_ref()
                .map(|c| match locale {
                    Locale::ZhCn => format!("在线网关: {}", c.base_url),
                    Locale::EnUs => format!("Live Gateway: {}", c.base_url),
                })
                .unwrap_or_else(|| {
                    tr(
                        locale,
                        "Gateway: Mock Mode (connect qioqiod in Dev Panel)",
                        "网关：Mock 模式（请在开发者面板连接 qioqiod）",
                    )
                    .to_owned()
                });

            struct DefaultModelChoice {
                id: String,
                title: String,
                meta: String,
                is_mock: bool,
            }

            let mut ready_provider_ids = std::collections::HashSet::new();
            for prov in &live_providers {
                if prov.enabled && (prov.key_stored || prov.is_local()) {
                    ready_provider_ids.insert(prov.id.as_str());
                }
            }
            for sub in &live_subscriptions {
                if sub.enabled && sub.token_stored {
                    ready_provider_ids.insert(sub.id.as_str());
                    ready_provider_ids.insert(sub.adapter_id.as_str());
                }
            }

            let mut seen_models = std::collections::HashSet::new();
            let mut model_choices: Vec<DefaultModelChoice> = Vec::new();
            for m in &live_catalog {
                if !m.enabled || ready_provider_ids.is_empty() {
                    continue;
                }
                let prov_str = if m.providers.is_empty() {
                    tr(locale, "Gateway", "网关").to_owned()
                } else {
                    let matched: Vec<&str> = m
                        .providers
                        .iter()
                        .filter(|pid| ready_provider_ids.contains(pid.as_str()))
                        .map(String::as_str)
                        .collect();
                    if matched.is_empty() {
                        continue;
                    }
                    matched.join(", ")
                };
                if seen_models.insert(m.id.clone()) {
                    let display = if m.label.trim().is_empty() {
                        m.id.clone()
                    } else {
                        m.label.clone()
                    };
                    let meta = if m.context.trim().is_empty() {
                        m.id.clone()
                    } else {
                        m.context.trim().to_owned()
                    };
                    model_choices.push(DefaultModelChoice {
                        id: m.id.clone(),
                        title: format!("{display} ({prov_str})"),
                        meta,
                        is_mock: false,
                    });
                }
            }
            for sub in &live_subscriptions {
                if !sub.enabled || !sub.token_stored {
                    continue;
                }
                let sub_models = sub.available_models.iter().cloned().chain(
                    sub.discovered_models
                        .iter()
                        .filter(|m| m.available)
                        .map(|m| m.id.clone()),
                );
                for mid in sub_models {
                    if seen_models.insert(mid.clone()) {
                        model_choices.push(DefaultModelChoice {
                            id: mid.clone(),
                            title: format!("{mid} ({} OAuth)", sub.label),
                            meta: "OAuth".to_owned(),
                            is_mock: false,
                        });
                    }
                }
            }
            for prov in &live_providers {
                if !prov.enabled || (!prov.key_stored && !prov.is_local()) {
                    continue;
                }
                if let Some(ref discovered) = prov.discovered_models {
                    for mid in discovered {
                        if seen_models.insert(mid.clone()) {
                            model_choices.push(DefaultModelChoice {
                                id: mid.clone(),
                                title: format!("{mid} ({})", prov.display_name()),
                                meta: prov.protocol.clone(),
                                is_mock: false,
                            });
                        }
                    }
                }
            }
            if is_dev_mode {
                for m in catalog_models() {
                    if seen_models.insert(m.id.clone()) {
                        model_choices.push(DefaultModelChoice {
                            id: m.id,
                            title: format!("{} ({})", m.display_name, m.provider),
                            meta: format!(
                                "{}k {}",
                                m.context_limit / 1000,
                                tr(locale, "ctx", "上下文")
                            ),
                            is_mock: true,
                        });
                    }
                }
            }

            v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Gateway Providers (qioqiod Control API)",
                                            "网关供应商（qioqiod 控制 API）",
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .child(
                                            action_button(
                                                "set-gw-refresh",
                                                tr(locale, "Refresh", "刷新"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_refresh.update(cx, |s, cx| {
                                                    s.refresh_gateway_providers(cx);
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                "set-gw-add-ollama",
                                                tr(locale, "+ Local Ollama", "+ 本地 Ollama"),
                                                ControlTone::Primary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let req = CreateGatewayProviderRequest {
                                                    id: "local-ollama".to_owned(),
                                                    name: "Local Ollama".to_owned(),
                                                    base_url: "http://127.0.0.1:11434/v1"
                                                        .to_owned(),
                                                    protocol: "openai-compat".to_owned(),
                                                    local: true,
                                                    discovered_models: None,
                                                };
                                                st_add_local.update(cx, |s, cx| {
                                                    s.create_gateway_provider(req, cx);
                                                });
                                            }),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(if live_gw.is_some() {
                                    palette.success
                                } else {
                                    palette.text_muted
                                })
                                .child(gw_label),
                        )
                        .children(live_err.map(|err| {
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.danger)
                                .child(err)
                        }))
                        .children(live_providers.into_iter().map(|prov| {
                            let pid = prov.id.clone();
                            let st_del = app_state.clone();
                            let key_badge = if prov.key_stored {
                                tr(locale, "key", "已存密钥")
                            } else {
                                tr(locale, "no-key", "无密钥")
                            };
                            h_flex()
                                .id(ElementId::Name(format!("set-prov-{}", prov.id).into()))
                                .p_2()
                                .rounded_md()
                                .justify_between()
                                .items_center()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border)
                                .child(
                                    v_flex()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "{} · {} ({})",
                                                    prov.id, prov.protocol, key_badge
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(11.0))
                                                .text_color(palette.text_muted)
                                                .child(prov.base_url),
                                        ),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-prov-del-{}", prov.id).into(),
                                        ),
                                        tr(locale, "Delete", "删除"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = pid.clone();
                                        st_del.update(cx, |s, cx| {
                                            s.delete_gateway_provider(id, cx);
                                        });
                                    }),
                                )
                        })),
                )
                .children(live_usage.map(|report| {
                    let total_reqs: u64 = report.buckets.iter().map(|b| b.requests).sum();
                    let total_in: u64 = report.buckets.iter().map(|b| b.tokens_in).sum();
                    let total_out: u64 = report.buckets.iter().map(|b| b.tokens_out).sum();
                    let total_err: u64 = report.buckets.iter().map(|b| b.errors).sum();
                    let coverage_note = report
                        .coverage
                        .as_ref()
                        .map(|c| c.note.clone())
                        .unwrap_or_else(|| {
                            tr(
                                locale,
                                "Observed Gateway traffic only",
                                "仅统计经过网关的观测流量",
                            )
                            .to_owned()
                        });

                    v_flex()
                        .p_2p5()
                        .gap_1p5()
                        .rounded_lg()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "实时网关用量 · {total_reqs} 次请求 · {total_in} 输入 / {total_out} 输出 · {total_err} 错误"
                                    ),
                                    Locale::EnUs => format!(
                                        "Live Gateway Usage · {total_reqs} reqs · {total_in} in / {total_out} out · {total_err} errs"
                                    ),
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(coverage_note),
                        )
                        .children(report.buckets.into_iter().take(4).map(|b| {
                            let cost_label = b
                                .cost_estimate
                                .map(|c| format!("${c:.4}"))
                                .unwrap_or_else(|| {
                                    tr(locale, "unpriced", "未定价").to_owned()
                                });
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_secondary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "{} · {} 请求 · {} 输入 / {} 输出 · {}",
                                        b.key, b.requests, b.tokens_in, b.tokens_out, cost_label
                                    ),
                                    Locale::EnUs => format!(
                                        "{} · {} req · {} in / {} out · {}",
                                        b.key, b.requests, b.tokens_in, b.tokens_out, cost_label
                                    ),
                                })
                        }))
                }))
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Default Agent Model", "默认 Agent 模型")),
                )
                .children(if model_choices.is_empty() {
                    vec![
                        div()
                            .p_2p5()
                            .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                "暂无已配置的可用模型，请前往 Resources → Providers 配置 API Key、OAuth 订阅或本地服务。"
                            } else {
                                "No configured models yet. Configure an API key, OAuth subscription, or local service under Resources → Providers."
                            })
                            .into_any_element(),
                    ]
                } else {
                    let mock_badge_text = if locale == Locale::ZhCn {
                        "静态 MOCK"
                    } else {
                        "STATIC MOCK"
                    };
                    model_choices
                        .into_iter()
                        .map(|m| {
                            let selected = m.id == cfg.default_model_id;
                            let mid = m.id.clone();
                            let is_mock = m.is_mock;
                            let st = app_state.clone();
                            h_flex()
                                .id(ElementId::Name(format!("set-mdl-{}", m.id).into()))
                                .cursor_pointer()
                                .p_2p5()
                                .rounded_lg()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .bg(if is_mock {
                                    if selected {
                                        palette.warning_soft
                                    } else {
                                        palette.warning_soft.opacity(0.32)
                                    }
                                } else if selected {
                                    palette.accent_soft
                                } else {
                                    palette.bg_surface
                                })
                                .border_1()
                                .border_color(if is_mock {
                                    if selected {
                                        palette.warning
                                    } else {
                                        palette.warning.opacity(0.5)
                                    }
                                } else if selected {
                                    palette.accent
                                } else {
                                    palette.border
                                })
                                .on_click(move |_, _, cx| {
                                    let id = mid.clone();
                                    st.update(cx, |s, cx| {
                                        s.store.config.default_model_id = id.clone();
                                        s.store.set_active_model(&id);
                                        if let Some(tid) = s.store.active_thread_id.clone() {
                                            s.sync_bound_schedules_from_thread(&tid, cx);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(m.title),
                                        )
                                        .when(is_mock, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.warning_soft)
                                                    .border_1()
                                                    .border_color(palette.warning)
                                                    .text_size(palette.fs(9.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.warning)
                                                    .child(mock_badge_text),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .flex_shrink_0()
                                        .child(m.meta),
                                )
                                .into_any_element()
                        })
                        .collect()
                })
                .into_any_element()
        }
        SettingsTab::Gateway => {
            let store = &app_state.read(cx).store;
            let live_status = store.live_runtime_status.clone();
            let live_rules = store.live_rules.clone();
            let pending_approvals = store.live_gateway_approvals.clone();
            let ctrl_err = store.live_gateway_control_error.clone();
            let st_refresh = app_state.clone();

            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Gateway Runtime, Rules & Shared Approvals",
                                    "网关运行时、策略规则与共享审批",
                                )),
                        )
                        .child(
                            action_button(
                                "set-gw-ctrl-refresh",
                                tr(locale, "Refresh", "刷新"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.refresh_gateway_control(cx);
                                });
                            }),
                        ),
                )
                .children(ctrl_err.map(|err| {
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.danger)
                        .child(err)
                }))
                .children(live_status.map(|st| {
                    v_flex()
                        .p_2p5()
                        .gap_1()
                        .rounded_lg()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "阶段: {:?} · 网关: {:?} (:{}), 前端: {:?} (:{})",
                                        st.phase,
                                        st.gateway.state,
                                        st.gateway.port,
                                        st.frontend.state,
                                        st.frontend.port
                                    ),
                                    Locale::EnUs => format!(
                                        "Phase: {:?} · Gateway: {:?} (:{}), Frontend: {:?} (:{})",
                                        st.phase,
                                        st.gateway.state,
                                        st.gateway.port,
                                        st.frontend.state,
                                        st.frontend.port
                                    ),
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "系统代理: {:?} · 上游: {:?}",
                                        st.system_proxy.state, st.upstream.state
                                    ),
                                    Locale::EnUs => format!(
                                        "System Proxy: {:?} · Upstream: {:?}",
                                        st.system_proxy.state, st.upstream.state
                                    ),
                                }),
                        )
                }))
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(match locale {
                            Locale::ZhCn => format!("路由与策略规则 ({})", live_rules.len()),
                            Locale::EnUs => {
                                format!("Routing & Policy Rules ({})", live_rules.len())
                            }
                        }),
                )
                .children(live_rules.into_iter().take(10).map(|rule| {
                    let rid = rule.id.clone();
                    let is_default = rule.id == "default";
                    let enabled = rule.enabled;
                    let st_toggle = app_state.clone();
                    h_flex()
                        .p_2()
                        .rounded_md()
                        .justify_between()
                        .items_center()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(format!("{} ({})", rule.name, rule.id)),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "来源: {:?} · 24h 命中: {}",
                                                rule.origin, rule.hits24h
                                            ),
                                            Locale::EnUs => format!(
                                                "origin: {:?} · 24h hits: {}",
                                                rule.origin, rule.hits24h
                                            ),
                                        }),
                                ),
                        )
                        .child(
                            Switch::new(ElementId::Name(format!("set-rule-{}", rule.id).into()))
                                .checked(enabled)
                                .label(if is_default {
                                    tr(locale, "Default", "默认")
                                } else if enabled {
                                    tr(locale, "On", "开启")
                                } else {
                                    tr(locale, "Off", "关闭")
                                })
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
                }))
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(match locale {
                            Locale::ZhCn => {
                                format!("待处理网关权限审批 ({})", pending_approvals.len())
                            }
                            Locale::EnUs => format!(
                                "Pending Gateway Capability Approvals ({})",
                                pending_approvals.len()
                            ),
                        }),
                )
                .children(pending_approvals.into_iter().map(|appr| {
                    let aid_allow = appr.approval_id.clone();
                    let aid_deny = appr.approval_id.clone();
                    let st_allow = app_state.clone();
                    let st_deny = app_state.clone();
                    h_flex()
                        .p_2()
                        .rounded_md()
                        .justify_between()
                        .items_center()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.warning)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(format!(
                                            "{} [{}]",
                                            appr.capability_name, appr.capability_kind
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(appr.side_effects_hint),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-appr-allow-{}", appr.approval_id).into(),
                                        ),
                                        tr(locale, "Allow Once", "仅允许本次"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = aid_allow.clone();
                                        st_allow.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_once", cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-appr-deny-{}", appr.approval_id).into(),
                                        ),
                                        tr(locale, "Deny", "拒绝"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = aid_deny.clone();
                                        st_deny.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "deny_once", cx);
                                        });
                                    }),
                                ),
                        )
                }))
                .into_any_element()
        }
        SettingsTab::Environment => {
            let st_open = app_state.clone();
            let blocking = store
                .env_check_report
                .as_ref()
                .map_or(0, crate::infra::env_check::EnvCheckReport::blocking_count);
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Environment & Self-Check", "环境与自检")),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(match locale {
                            Locale::ZhCn => format!(
                                "阻塞问题：{blocking} 项。打开完整“环境与自检”视图可一键安装或修复。"
                            ),
                            Locale::EnUs => format!(
                                "Blocking issues: {blocking}. Open the full Environment & Check view for one-click install/repair."
                            ),
                        }),
                )
                .child(
                    action_button(
                        "set-modal-open-env",
                        tr(locale, "Open Environment & Self-Check", "打开环境与自检"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_open.update(cx, |s, cx| {
                            s.store.settings_open = false;
                            s.store.primary_mode = crate::state::PrimaryMode::Settings;
                            s.store.settings_tab = SettingsTab::Environment;
                            s.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }),
                )
                .into_any_element()
        }
        target_tab @ (SettingsTab::ModelProviders
        | SettingsTab::Skills
        | SettingsTab::Mcp
        | SettingsTab::Extensions) => {
            let st_open = app_state.clone();
            let title = target_tab.label_for(locale);
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .child(
                    action_button(
                        "set-modal-open-cap",
                        tr(locale, "Open in Settings", "在设置页中打开"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_open.update(cx, |s, cx| {
                            s.store.settings_open = false;
                            s.store.navigate_to_settings_tab(target_tab, 0.0, false);
                            cx.notify();
                        });
                    }),
                )
                .into_any_element()
        }
        SettingsTab::Modules => {
            let st_open = app_state.clone();
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Hot-Plug Modules", "热插拔模块")),
                )
                .child(
                    action_button(
                        "set-modal-open-modules",
                        tr(locale, "Open Modules Settings", "打开模块设置页"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_open.update(cx, |s, cx| {
                            s.store.settings_open = false;
                            s.store.primary_mode = crate::state::PrimaryMode::Settings;
                            s.store.settings_tab = SettingsTab::Modules;
                            cx.notify();
                        });
                    }),
                )
                .into_any_element()
        }
        SettingsTab::GitWorktrees => {
            let st_cp = app_state.clone();
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(
                            locale,
                            "Git Worktrees & Checkpoints",
                            "Git Worktree 与检查点",
                        )),
                )
                .child(
                    Switch::new("set-auto-cp")
                        .checked(cfg.auto_checkpoint)
                        .label(tr(
                            locale,
                            "Automatically snapshot `refs/qioqio/checkpoints/turn-N` after each turn",
                            "每轮结束后自动创建 `refs/qioqio/checkpoints/turn-N` 检查点快照",
                        ))
                        .on_change(move |v, _, cx| {
                            let val = *v;
                            st_cp.update(cx, |s, cx| {
                                s.store.config.auto_checkpoint = val;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(match locale {
                            Locale::ZhCn => {
                                format!("Worktree 分支前缀：`{}`", cfg.worktree_prefix)
                            }
                            Locale::EnUs => {
                                format!("Worktree branch prefix: `{}`", cfg.worktree_prefix)
                            }
                        }),
                )
                .into_any_element()
        }
        SettingsTab::StorageToml => {
            let toml_text = cfg.to_toml_string().unwrap_or_default();
            let st_reset = app_state.clone();
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "TOML Configuration & SQLite Path",
                                    "TOML 配置与 SQLite 路径",
                                )),
                        )
                        .child(
                            action_button(
                                "set-reset-defaults",
                                tr(locale, "Reset Defaults", "恢复默认"),
                                ControlTone::Danger,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_reset.update(cx, |s, cx| {
                                    s.store.reset_config();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .child(match locale {
                            Locale::ZhCn => format!("配置文件: {}", store.config_path.display()),
                            Locale::EnUs => format!("Config: {}", store.config_path.display()),
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .child(format!("SQLite (rusqlite): {}", store.db.path_label())),
                )
                .child(
                    div()
                        .p_2p5()
                        .rounded_lg()
                        .bg(palette.bg_code)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_secondary)
                        .child(toml_text),
                )
                .into_any_element()
        }
        SettingsTab::About => v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(palette.fonts.sm)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "QioQio Desktop", "QioQio Desktop")),
            )
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(format!(
                        "{}: v{}",
                        tr(locale, "Version", "版本"),
                        env!("CARGO_PKG_VERSION")
                    )),
            )
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(format!(
                        "{}: {} ({})",
                        tr(locale, "Platform", "平台"),
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    )),
            )
            .into_any_element(),
    }
}
