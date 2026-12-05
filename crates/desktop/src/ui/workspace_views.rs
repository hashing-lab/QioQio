use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px, rgb,
};

use crate::domain::{ThemePreference, UiDensity};
use crate::infra::http_client::CreateGatewayProviderRequest;
use crate::state::{AppState, IntegrationsTab, ResourcesTab, SettingsTab};
use crate::theme::{T3Palette, apply_t3_theme};

/// Flat, native left sub-navigation column shared by Resources, Integrations, and Settings.
/// Zero cards, zero uppercase micro-headers, zero pill counters — just typography & subtle hover.
fn render_subnav_column<T: Copy + PartialEq + 'static>(
    title: &'static str,
    items: &[(T, &'static str)],
    active: T,
    palette: &T3Palette,
    on_select: impl Fn(T, &mut App) + Clone + 'static,
) -> impl IntoElement {
    v_flex()
        .w(px(220.0))
        .h_full()
        .flex_shrink_0()
        .px_3()
        .py_3()
        .gap_1()
        .bg(palette.bg_sidebar)
        .border_r_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .px_2()
                .pb_2()
                .text_size(px(12.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_muted)
                .child(title),
        )
        .children(items.iter().map(|&(item, label)| {
            let selected = item == active;
            let cb = on_select.clone();
            div()
                .id(ElementId::Name(format!("subnav-{title}-{label}").into()))
                .cursor_pointer()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .text_size(px(13.0))
                .font_weight(if selected {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .bg(if selected {
                    palette.bg_row_active
                } else {
                    gpui_kit::transparent_black()
                })
                .text_color(if selected {
                    palette.text_primary
                } else {
                    palette.text_secondary
                })
                .hover(|s| {
                    if selected {
                        s
                    } else {
                        s.bg(palette.bg_row_hover)
                    }
                })
                .on_click(move |_, _, cx| cb(item, cx))
                .child(label)
        }))
}

fn flat_section_heading(title: &str, subtitle: Option<&str>, palette: &T3Palette) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .pb_2()
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .when_some(subtitle, |this, sub| {
            this.child(
                div()
                    .text_size(px(12.0))
                    .text_color(palette.text_muted)
                    .child(sub.to_owned()),
            )
        })
}

/// Primary `Resources` surface (Providers & Accounts / Models & Routing / Usage & Cost).
/// Strictly Anti-AI UI: flat layout, hairline row dividers, plain text metadata (no badges/pills).
pub fn render_resources_view(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.resources_tab;
    let live_gw = store.http_client.gateway_config();
    let live_providers = store.live_providers.clone();
    let live_rules = store.live_rules.clone();
    let live_usage = store.live_usage_report.clone();
    let live_requests = store.live_recent_requests.clone();
    let live_err = store.live_providers_error.clone();

    let st_nav = app_state.clone();
    let st_refresh = app_state.clone();
    let st_add_local = app_state.clone();

    let subnav_items: Vec<(ResourcesTab, &'static str)> = ResourcesTab::ALL
        .into_iter()
        .map(|t| (t, t.label()))
        .collect();

    h_flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .items_stretch()
        .child(render_subnav_column(
            "Resources",
            &subnav_items,
            active_tab,
            palette,
            move |tab, cx| {
                st_nav.update(cx, |s, cx| {
                    s.store.resources_tab = tab;
                    cx.notify();
                });
            },
        ))
        .child(
            v_flex()
                .id("resources-main-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .px_8()
                .py_6()
                .bg(palette.bg_canvas)
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(860.0))
                        .gap_6()
                        .child(match active_tab {
                            ResourcesTab::Providers => {
                                let gw_note = live_gw
                                    .as_ref()
                                    .map(|c| format!("Connected to {} · API keys stay in OS Keychain", c.base_url))
                                    .unwrap_or_else(|| {
                                        "Gateway not connected · Connect qioqiod in Settings to manage live providers"
                                            .to_owned()
                                    });
                                v_flex()
                                    .gap_4()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(flat_section_heading(
                                                "Providers & Accounts",
                                                Some(&gw_note),
                                                palette,
                                            ))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("res-prov-refresh")
                                                            .outline()
                                                            .small()
                                                            .label("Refresh")
                                                            .on_click(move |_, _, cx| {
                                                                st_refresh.update(cx, |s, cx| {
                                                                    s.refresh_gateway_providers(cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("res-prov-add-ollama")
                                                            .primary()
                                                            .small()
                                                            .label("Add Local Ollama")
                                                            .on_click(move |_, _, cx| {
                                                                let req = CreateGatewayProviderRequest {
                                                                    id: "local-ollama".to_owned(),
                                                                    name: "Local Ollama".to_owned(),
                                                                    base_url: "http://127.0.0.1:11434/v1".to_owned(),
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
                                    .children(live_err.map(|err| {
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(palette.danger)
                                            .child(err)
                                    }))
                                    .child(
                                        v_flex()
                                            .border_t_1()
                                            .border_color(palette.border_subtle)
                                            .when(live_providers.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_6()
                                                        .text_size(px(13.0))
                                                        .text_color(palette.text_muted)
                                                        .child("No providers loaded yet. Start qioqiod and click Refresh."),
                                                )
                                            })
                                            .children(live_providers.into_iter().map(|prov| {
                                                let pid = prov.id.clone();
                                                let st_del = app_state.clone();
                                                let key_state = if prov.has_key {
                                                    "Key stored in Keychain"
                                                } else {
                                                    "No key stored"
                                                };
                                                h_flex()
                                                    .py_3()
                                                    .justify_between()
                                                    .items_center()
                                                    .border_b_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        v_flex()
                                                            .gap_0p5()
                                                            .child(
                                                                h_flex()
                                                                    .gap_2p5()
                                                                    .items_baseline()
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(13.5))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(prov.id.clone()),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(12.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(format!(
                                                                                "{} · {}",
                                                                                prov.protocol, key_state
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .text_color(palette.text_secondary)
                                                                    .child(prov.base_url),
                                                            ),
                                                    )
                                                    .child(
                                                        Button::new(ElementId::Name(
                                                            format!("res-del-{}", prov.id).into(),
                                                        ))
                                                        .ghost()
                                                        .small()
                                                        .label("Remove")
                                                        .on_click(move |_, _, cx| {
                                                            let id = pid.clone();
                                                            st_del.update(cx, |s, cx| {
                                                                s.delete_gateway_provider(id, cx);
                                                            });
                                                        }),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                            ResourcesTab::Routing => v_flex()
                                .gap_4()
                                .child(flat_section_heading(
                                    "Models & Routing Rules",
                                    Some("Single ordered rule list shared across Agent quick policies and Gateway routing."),
                                    palette,
                                ))
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .when(live_rules.is_empty(), |this| {
                                            this.child(
                                                div()
                                                    .py_6()
                                                    .text_size(px(13.0))
                                                    .text_color(palette.text_muted)
                                                    .child("No routing rules loaded. Connect qioqiod and refresh."),
                                            )
                                        })
                                        .children(live_rules.into_iter().map(|rule| {
                                            let rid = rule.id.clone();
                                            let is_default = rule.id == "default";
                                            let enabled = rule.enabled;
                                            let st_toggle = app_state.clone();
                                            h_flex()
                                                .py_3()
                                                .justify_between()
                                                .items_center()
                                                .border_b_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    v_flex()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(rule.name),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "{} · {:?} · {} hits (24h)",
                                                                    rule.id, rule.origin, rule.hits24h
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    Switch::new(ElementId::Name(
                                                        format!("res-rule-{}", rule.id).into(),
                                                    ))
                                                    .checked(enabled)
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
                                        })),
                                )
                                .into_any_element(),
                            ResourcesTab::Usage => {
                                let (reqs, tin, tout, errs) = live_usage
                                    .as_ref()
                                    .map(|r| {
                                        (
                                            r.buckets.iter().map(|b| b.requests).sum::<u64>(),
                                            r.buckets.iter().map(|b| b.tokens_in).sum::<u64>(),
                                            r.buckets.iter().map(|b| b.tokens_out).sum::<u64>(),
                                            r.buckets.iter().map(|b| b.errors).sum::<u64>(),
                                        )
                                    })
                                    .unwrap_or((0, 0, 0, 0));

                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        "Usage & Cost",
                                        Some("Observed traffic only. Unknown rates are reported honestly as unpriced."),
                                        palette,
                                    ))
                                    // Flat inline telemetry strip (space before border)
                                    .child(
                                        h_flex()
                                            .gap_8()
                                            .py_3()
                                            .border_t_1()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .child(metric_col("Requests", &reqs.to_string(), palette))
                                            .child(metric_col("Input tokens", &tin.to_string(), palette))
                                            .child(metric_col("Output tokens", &tout.to_string(), palette))
                                            .child(metric_col("Errors", &errs.to_string(), palette)),
                                    )
                                    .when_some(live_usage, |this, report| {
                                        this.child(
                                            v_flex()
                                                .children(report.buckets.into_iter().map(|b| {
                                                    let cost = b
                                                        .cost_estimate
                                                        .map(|c| format!("${c:.4}"))
                                                        .unwrap_or_else(|| "unpriced".to_owned());
                                                    h_flex()
                                                        .py_2p5()
                                                        .justify_between()
                                                        .border_b_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            div()
                                                                .text_size(px(13.0))
                                                                .text_color(palette.text_primary)
                                                                .child(b.key),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "{} req · {} in / {} out · {}",
                                                                    b.requests, b.tokens_in, b.tokens_out, cost
                                                                )),
                                                        )
                                                })),
                                        )
                                    })
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child("Recent Requests"),
                                            )
                                            .when(live_requests.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("No recent Gateway requests recorded."),
                                                )
                                            })
                                            .children(live_requests.into_iter().take(12).map(|req| {
                                                let model = req
                                                    .actual_model
                                                    .or(req.original_model)
                                                    .unwrap_or_else(|| "unknown".to_owned());
                                                let code = req
                                                    .code
                                                    .map(|c| c.to_string())
                                                    .unwrap_or_else(|| "-".to_owned());
                                                let ms = req
                                                    .latency
                                                    .map(|l| format!("{l:.0}ms"))
                                                    .unwrap_or_else(|| "-".to_owned());
                                                h_flex()
                                                    .py_2()
                                                    .justify_between()
                                                    .border_b_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(palette.text_primary)
                                                            .child(format!("{} · {}", req.provider, model)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(palette.text_muted)
                                                            .child(format!("HTTP {code} · {ms}")),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                        }),
                ),
        )
}

/// Primary `Integrations` surface (External Agents / Skills & MCP / Browser Extension / Endpoints).
pub fn render_integrations_view(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.integrations_tab;
    let st_nav = app_state.clone();

    let subnav_items: Vec<(IntegrationsTab, &'static str)> = IntegrationsTab::ALL
        .into_iter()
        .map(|t| (t, t.label()))
        .collect();

    let (heading, subtitle, note) = match active_tab {
        IntegrationsTab::Agents => (
            "External Agents",
            "ACP adapters and local coding tools discovered on this host.",
            "Installed adapters (claude-agent-acp, pi-acp, codex) and Gateway discovery integrate here in M4.2.",
        ),
        IntegrationsTab::Capabilities => (
            "Skills & MCP",
            "Unified view of workspace skills, external MCP servers, and capability governance.",
            "Connected MCP servers and skill toggles wire to qioqiod /api/capabilities/* in M4.2.",
        ),
        IntegrationsTab::Browser => (
            "Browser Extension",
            "MV3 web AI bridge with explicit workspace disclosure approval.",
            "Pair the browser extension via qioqiod /api/extension/pair/* while keeping workspace data opt-in.",
        ),
        IntegrationsTab::Endpoints => (
            "Endpoints & Bypass",
            "LLM endpoint allowlist and domain bypass rules for optional Gateway routing.",
            "Hosts outside the endpoint allowlist always passthrough safely without inspection.",
        ),
    };

    h_flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .items_stretch()
        .child(render_subnav_column(
            "Integrations",
            &subnav_items,
            active_tab,
            palette,
            move |tab, cx| {
                st_nav.update(cx, |s, cx| {
                    s.store.integrations_tab = tab;
                    cx.notify();
                });
            },
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .px_8()
                .py_6()
                .bg(palette.bg_canvas)
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(860.0))
                        .gap_4()
                        .child(flat_section_heading(heading, Some(subtitle), palette))
                        .child(
                            div()
                                .py_4()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .text_size(px(13.0))
                                .text_color(palette.text_secondary)
                                .child(note),
                        ),
                ),
        )
}

/// Primary `Settings` surface (pinned at bottom of Left Rail; flat native settings layout).
pub fn render_settings_view(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.settings_tab;
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let st_nav = app_state.clone();
    let st_dark = app_state.clone();
    let st_light = app_state.clone();
    let st_density = app_state.clone();
    let st_save = app_state.clone();
    let st_refresh = app_state.clone();

    let subnav_items: Vec<(SettingsTab, &'static str)> = SettingsTab::ALL
        .into_iter()
        .map(|t| (t, t.label()))
        .collect();

    h_flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .items_stretch()
        .child(render_subnav_column(
            "Settings",
            &subnav_items,
            active_tab,
            palette,
            move |tab, cx| {
                st_nav.update(cx, |s, cx| {
                    s.store.settings_tab = tab;
                    cx.notify();
                });
            },
        ))
        .child(
            v_flex()
                .id("settings-main-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .px_8()
                .py_6()
                .bg(palette.bg_canvas)
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(780.0))
                        .gap_6()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(flat_section_heading(
                                    match active_tab {
                                        SettingsTab::General => "General",
                                        SettingsTab::Appearance => "Appearance",
                                        SettingsTab::Models => "Default Models",
                                        SettingsTab::Gateway => "System Service, Network & Approvals",
                                        SettingsTab::GitWorktrees => "Git & Worktrees",
                                        SettingsTab::StorageToml => "Storage & Configuration",
                                    },
                                    Some(match active_tab {
                                        SettingsTab::General => {
                                            "Theme, workspace density, and unified qioqiod service overview."
                                        }
                                        SettingsTab::Appearance => {
                                            "QioQio Midnight and QioQio Cream share native gpui-kit Theme tokens."
                                        }
                                        SettingsTab::Models => {
                                            "Default model and reasoning effort used for new Workspace threads."
                                        }
                                        SettingsTab::Gateway => {
                                            "qioqiod lifecycle, optional system proxy takeover, and approval audit history."
                                        }
                                        SettingsTab::GitWorktrees => {
                                            "Branch prefix and pre-turn checkpoint defaults for isolated worktrees."
                                        }
                                        SettingsTab::StorageToml => {
                                            "Local TOML preferences and SQLite WAL cache paths."
                                        }
                                    }),
                                    palette,
                                ))
                                .child(
                                    Button::new("set-view-save-toml")
                                        .outline()
                                        .small()
                                        .label("Save Config")
                                        .on_click(move |_, _, cx| {
                                            st_save.update(cx, |s, cx| {
                                                s.store.save_config();
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        // Theme picker row (clean minimal border only on selection)
                        .child(
                            h_flex()
                                .gap_3()
                                .child(theme_option(
                                    "QioQio Midnight",
                                    "Warm ink charcoal · ivory text · cat-eye blue",
                                    rgb(0x15181D).into(),
                                    rgb(0x78B4E5).into(),
                                    cfg.theme_mode == ThemePreference::Dark,
                                    palette,
                                    move |cx| {
                                        st_dark.update(cx, |s, cx| {
                                            s.store.config.theme_mode = ThemePreference::Dark;
                                            cx.notify();
                                        });
                                        apply_t3_theme(ThemePreference::Dark, cx);
                                    },
                                ))
                                .child(theme_option(
                                    "QioQio Cream",
                                    "Warm paper cream · ink text · cat-eye blue",
                                    rgb(0xFAF7F2).into(),
                                    rgb(0x326DA0).into(),
                                    cfg.theme_mode == ThemePreference::Light,
                                    palette,
                                    move |cx| {
                                        st_light.update(cx, |s, cx| {
                                            s.store.config.theme_mode = ThemePreference::Light;
                                            cx.notify();
                                        });
                                        apply_t3_theme(ThemePreference::Light, cx);
                                    },
                                )),
                        )
                        // Flat settings rows separated by hairlines
                        .child(
                            v_flex()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    h_flex()
                                        .py_3p5()
                                        .justify_between()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .text_color(palette.text_primary)
                                                        .child("Compact thread rows"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child("Show denser vertical spacing in Workspace sidebar."),
                                                ),
                                        )
                                        .child(
                                            Switch::new("set-view-compact")
                                                .checked(cfg.density == UiDensity::Compact)
                                                .on_change(move |_, _, cx| {
                                                    st_density.update(cx, |s, cx| {
                                                        s.store.toggle_density();
                                                        cx.notify();
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .py_3p5()
                                        .justify_between()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .text_color(palette.text_primary)
                                                        .child("qioqiod Unified Service & Network Takeover"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child(match &live_status {
                                                            Some(st) => format!(
                                                                "Phase: {:?} · Gateway :{} · Frontend :{} · System Proxy: {:?}",
                                                                st.phase,
                                                                st.gateway.port,
                                                                st.frontend.port,
                                                                st.system_proxy.state
                                                            ),
                                                            None => "Optional system proxy takeover is Not Enabled (not a fault).".to_owned(),
                                                        }),
                                                ),
                                        )
                                        .child(
                                            Button::new("set-view-refresh-gw")
                                                .outline()
                                                .small()
                                                .label("Refresh Status")
                                                .on_click(move |_, _, cx| {
                                                    st_refresh.update(cx, |s, cx| {
                                                        s.refresh_gateway_control(cx);
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .py_3p5()
                                        .justify_between()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .text_color(palette.text_primary)
                                                        .child("Configuration & Local Cache"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "{} · SQLite {}",
                                                            store.config_path.display(),
                                                            store.db.path_label()
                                                        )),
                                                ),
                                        ),
                                ),
                        ),
                ),
        )
}

fn metric_col(label: &str, value: &str, palette: &T3Palette) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(18.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(value.to_owned()),
        )
}

fn theme_option(
    title: &str,
    subtitle: &str,
    bg_swatch: gpui_kit::Hsla,
    accent_swatch: gpui_kit::Hsla,
    selected: bool,
    palette: &T3Palette,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    v_flex()
        .id(ElementId::Name(format!("theme-opt-{title}").into()))
        .flex_1()
        .cursor_pointer()
        .p_3p5()
        .gap_1p5()
        .rounded_md()
        .bg(if selected {
            palette.bg_surface
        } else {
            gpui_kit::transparent_black()
        })
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border_subtle
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .on_click(move |_, _, cx| on_click(cx))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded_full()
                                .bg(bg_swatch)
                                .border_1()
                                .border_color(palette.border),
                        )
                        .child(
                            div()
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded_full()
                                .bg(accent_swatch),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child(subtitle.to_owned()),
        )
}
