use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::domain::{ThemePreference, UiDensity, catalog_models};
use crate::infra::http_client::CreateGatewayProviderRequest;
use crate::state::{AppState, SettingsTab};
use crate::theme::{T3Palette, apply_t3_theme};

pub fn render_settings_modal(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let active_tab = app_state.read(cx).store.settings_tab;
    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_save = app_state.clone();

    div()
        .id("settings-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, _, cx| {
            st_bg.update(cx, |s, cx| {
                s.store.settings_open = false;
                cx.notify();
            });
        })
        .child(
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
                                        .child("Settings · QioQio Desktop"),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("set-save-toml")
                                        .primary()
                                        .xsmall()
                                        .label("Save TOML")
                                        .on_click(move |_, _, cx| {
                                            st_save.update(cx, |s, cx| {
                                                s.store.save_config();
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("set-close")
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(LucideIcon::X))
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
                                        .child(tab.label())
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
                                    app_state, active_tab, palette, cx,
                                )),
                        ),
                ),
        )
}

fn render_settings_tab_body(
    app_state: &Entity<AppState>,
    tab: SettingsTab,
    palette: &T3Palette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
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
                        .child("General Workspace Preferences"),
                )
                .child(
                    Switch::new("set-dev-start")
                        .checked(cfg.dev_panel_open_on_start)
                        .label("Open Developer Panel on startup")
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
                        .label("Prefer ephemeral in-memory SQLite on next launch")
                        .on_change(move |v, _, cx| {
                            let val = *v;
                            st_mem.update(cx, |s, cx| {
                                s.store.config.use_in_memory_db = val;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    v_flex()
                        .pt_2()
                        .gap_1()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child("Keyboard Shortcuts:")
                        .child("Ctrl+B Sidebar · Ctrl+D Diff · Ctrl+J Terminal · Ctrl+K Palette")
                        .child("Ctrl+Shift+D Dev Panel · Ctrl+N New Thread · Shift+Tab Mode"),
                )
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
                        .child("Appearance & Theme"),
                )
                .child(
                    Switch::new("set-dark")
                        .checked(cfg.theme_mode == ThemePreference::Dark)
                        .label("Dark Mode (T3 Code Obsidian)")
                        .on_change(move |_, _, cx| {
                            let next = st_theme.update(cx, |s, cx| {
                                s.store.toggle_theme();
                                let m = s.store.config.theme_mode;
                                cx.notify();
                                m
                            });
                            apply_t3_theme(next, cx);
                        }),
                )
                .child(
                    Switch::new("set-compact")
                        .checked(cfg.density == UiDensity::Compact)
                        .label("Compact Thread Rows")
                        .on_change(move |_, _, cx| {
                            st_density.update(cx, |s, cx| {
                                s.store.toggle_density();
                                cx.notify();
                            });
                        }),
                )
                .child({
                    let current_font = cfg.clamped_ui_font_size();
                    let presets: &[(&str, f32)] = &[
                        ("13px", 13.0),
                        ("15px", 15.0),
                        ("16.5px", 16.5),
                        ("18px", 18.0),
                    ];
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(format!("Interface Font Size ({current_font:.1}px)")),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .children(presets.iter().map(|&(lbl, sz)| {
                                    let active = (current_font - sz).abs() < 0.25;
                                    let st_f = app_state.clone();
                                    Button::new(ElementId::Name(
                                        format!("modal-font-{lbl}").into(),
                                    ))
                                    .xsmall()
                                    .outline()
                                    .bg(if active {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .label(lbl)
                                    .on_click(move |_, _, cx| {
                                        st_f.update(cx, |s, cx| {
                                            s.store.set_ui_font_size(sz);
                                            cx.notify();
                                        });
                                    })
                                })),
                        )
                })
                .into_any_element()
        }
        SettingsTab::Models => {
            let store = &app_state.read(cx).store;
            let live_gw = store.http_client.gateway_config();
            let live_providers = store.live_providers.clone();
            let live_err = store.live_providers_error.clone();
            let live_usage = store.live_usage_report.clone();
            let st_refresh = app_state.clone();
            let st_add_local = app_state.clone();
            let gw_label = live_gw
                .as_ref()
                .map(|c| format!("Live Gateway: {}", c.base_url))
                .unwrap_or_else(|| "Gateway: Mock Mode (connect qioqiod in Dev Panel)".to_owned());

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
                                        .child("Gateway Providers (qioqiod Control API)"),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new("set-gw-refresh")
                                                .outline()
                                                .xsmall()
                                                .label("Refresh")
                                                .on_click(move |_, _, cx| {
                                                    st_refresh.update(cx, |s, cx| {
                                                        s.refresh_gateway_providers(cx);
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("set-gw-add-ollama")
                                                .primary()
                                                .xsmall()
                                                .label("+ Local Ollama")
                                                .on_click(move |_, _, cx| {
                                                    let req = CreateGatewayProviderRequest {
                                                        id: "local-ollama".to_owned(),
                                                        name: "Local Ollama".to_owned(),
                                                        base_url: "http://127.0.0.1:11434/v1"
                                                            .to_owned(),
                                                        protocol: "openai-compat".to_owned(),
                                                        local: true,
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
                            let key_badge = if prov.key_stored { "key" } else { "no-key" };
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
                                    Button::new(ElementId::Name(
                                        format!("set-prov-del-{}", prov.id).into(),
                                    ))
                                    .ghost()
                                    .xsmall()
                                    .label("Delete")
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
                        .unwrap_or_else(|| "Observed Gateway traffic only".to_owned());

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
                                .child(format!(
                                    "Live Gateway Usage · {total_reqs} reqs · {total_in} in / {total_out} out · {total_err} errs"
                                )),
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
                                .unwrap_or_else(|| "unpriced".to_owned());
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "{} · {} req · {} in / {} out · {}",
                                    b.key, b.requests, b.tokens_in, b.tokens_out, cost_label
                                ))
                        }))
                }))
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("Default Agent Model"),
                )
                .children(catalog_models().into_iter().map(|m| {
                    let selected = m.id == cfg.default_model_id;
                    let mid = m.id.clone();
                    let st = app_state.clone();
                    h_flex()
                        .id(ElementId::Name(format!("set-mdl-{}", m.id).into()))
                        .cursor_pointer()
                        .p_2p5()
                        .rounded_lg()
                        .justify_between()
                        .bg(if selected {
                            palette.accent_soft
                        } else {
                            palette.bg_surface
                        })
                        .border_1()
                        .border_color(if selected {
                            palette.accent
                        } else {
                            palette.border
                        })
                        .on_click(move |_, _, cx| {
                            let id = mid.clone();
                            st.update(cx, |s, cx| {
                                s.store.config.default_model_id = id.clone();
                                s.store.set_active_model(&id);
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(format!("{} ({})", m.display_name, m.provider)),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(format!("{}k ctx", m.context_limit / 1000)),
                        )
                }))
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
                                .child("Gateway Runtime, Rules & Shared Approvals"),
                        )
                        .child(
                            Button::new("set-gw-ctrl-refresh")
                                .outline()
                                .xsmall()
                                .label("Refresh")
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
                                .child(format!(
                                    "Phase: {:?} · Gateway: {:?} (:{}), Frontend: {:?} (:{})",
                                    st.phase,
                                    st.gateway.state,
                                    st.gateway.port,
                                    st.frontend.state,
                                    st.frontend.port
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "System Proxy: {:?} · Upstream: {:?}",
                                    st.system_proxy.state, st.upstream.state
                                )),
                        )
                }))
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(format!("Routing & Policy Rules ({})", live_rules.len())),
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
                                        .child(format!(
                                            "origin: {:?} · 24h hits: {}",
                                            rule.origin, rule.hits24h
                                        )),
                                ),
                        )
                        .child(
                            Switch::new(ElementId::Name(format!("set-rule-{}", rule.id).into()))
                                .checked(enabled)
                                .label(if is_default {
                                    "Default"
                                } else if enabled {
                                    "On"
                                } else {
                                    "Off"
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
                        .child(format!(
                            "Pending Gateway Capability Approvals ({})",
                            pending_approvals.len()
                        )),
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
                                .gap_1()
                                .child(
                                    Button::new(ElementId::Name(
                                        format!("set-appr-allow-{}", appr.approval_id).into(),
                                    ))
                                    .primary()
                                    .xsmall()
                                    .label("Allow Once")
                                    .on_click(move |_, _, cx| {
                                        let id = aid_allow.clone();
                                        st_allow.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_once", cx);
                                        });
                                    }),
                                )
                                .child(
                                    Button::new(ElementId::Name(
                                        format!("set-appr-deny-{}", appr.approval_id).into(),
                                    ))
                                    .danger()
                                    .xsmall()
                                    .label("Deny")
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
                        .child("Environment & Self-Check"),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(format!(
                            "Blocking issues: {blocking}. Open the full Environment & Check view for one-click install/repair."
                        )),
                )
                .child(
                    Button::new("set-modal-open-env")
                        .primary()
                        .small()
                        .label("Open Environment & Self-Check")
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
        SettingsTab::GitWorktrees => {
            let st_cp = app_state.clone();
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("Git Worktrees & Checkpoints"),
                )
                .child(
                    Switch::new("set-auto-cp")
                        .checked(cfg.auto_checkpoint)
                        .label("Automatically snapshot `refs/t3/checkpoints/turn-N` after each turn")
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
                        .child(format!("Worktree branch prefix: `{}`", cfg.worktree_prefix)),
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
                                .child("TOML Configuration & SQLite Path"),
                        )
                        .child(
                            Button::new("set-reset-defaults")
                                .danger()
                                .xsmall()
                                .label("Reset Defaults")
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
                        .child(format!("Config: {}", store.config_path.display())),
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
    }
}
