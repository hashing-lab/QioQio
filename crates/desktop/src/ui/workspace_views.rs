use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::domain::{ContextChipKind, ThemePreference, ToastLevel, UiDensity};
use crate::i18n::{LanguagePreference, UiText, t};
use crate::infra::config::WindowCloseBehavior;
use crate::infra::env_check::{DetectedCredentialKind, EnvCheckCategory, EnvCheckSeverity};
use crate::infra::http_client::{CreateGatewayProviderRequest, GatewayProviderSummary};
use crate::state::{AppState, IntegrationsTab, PrimaryMode, ResourcesTab, SettingsTab};
use crate::theme::{T3Palette, apply_t3_theme_resolved};
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};

/// Interactive GPUI `InputState` handles owned by `DesktopShell` and passed into M4.2 views.
pub struct WorkspaceViewInputs<'a> {
    pub provider_name: &'a Entity<InputState>,
    pub provider_url: &'a Entity<InputState>,
    pub add_provider_key: &'a Entity<InputState>,
    pub provider_key: &'a Entity<InputState>,
    pub oauth_code: &'a Entity<InputState>,
    pub dry_run_model: &'a Entity<InputState>,
    pub remote_ws_url: &'a Entity<InputState>,
    pub remote_ws_token: &'a Entity<InputState>,
}

/// Mandatory hover tooltip for all vendor-prohibited / abuse-blocked proxy entries.
pub const ANTI_ABUSE_TOOLTIP: &str = "QioQio 不支持滥用";

struct ProviderTemplate {
    label: &'static str,
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    protocol: &'static str,
    local: bool,
    abuse_blocked: bool,
}

const PROVIDER_TEMPLATES: &[ProviderTemplate] = &[
    ProviderTemplate {
        label: "Anthropic",
        id: "anthropic",
        name: "Anthropic",
        base_url: "https://api.anthropic.com",
        protocol: "anthropic",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "OpenAI",
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "DeepSeek",
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Gemini",
        id: "google-gemini",
        name: "Google Gemini",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "BigModel",
        id: "bigmodel-glm",
        name: "BigModel (GLM Official)",
        base_url: "https://open.bigmodel.cn/api/coding/paas/v4",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "OpenRouter",
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Moonshot",
        id: "moonshot",
        name: "Moonshot (Kimi)",
        base_url: "https://api.moonshot.cn/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "MiniMax",
        id: "minimax",
        name: "MiniMax",
        base_url: "https://api.minimax.chat/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Ollama",
        id: "local-ollama",
        name: "Local Ollama",
        base_url: "http://127.0.0.1:11434/v1",
        protocol: "openai-compat",
        local: true,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Custom",
        id: "custom-provider",
        name: "Custom Provider",
        base_url: "https://api.example.com/v1",
        protocol: "openai-compat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Antigravity (Proxy)",
        id: "antigravity-reverse-proxy",
        name: "Antigravity Reverse Proxy",
        base_url: "",
        protocol: "blocked",
        local: false,
        abuse_blocked: true,
    },
];

struct BlockedAbuseChannel {
    id: &'static str,
    title: &'static str,
    official_reason: &'static str,
}

/// Hard anti-abuse redline (AGENTS.md): applies strictly to Antigravity only.
const BLOCKED_ABUSE_CHANNELS: &[BlockedAbuseChannel] = &[BlockedAbuseChannel {
    id: "antigravity-reverse-proxy",
    title: "Antigravity (Reverse Proxy)",
    official_reason: "官方明确禁止反代 Antigravity 私有端点或复用本地 OAuth Token；合规接入请使用 Integrations → Antigravity ACP",
}];

fn slugify_provider_id(name: &str, fallback: &str) -> String {
    let slug: String = name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn friendly_protocol(proto: &str) -> &'static str {
    match proto.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "Anthropic API",
        "openai-compat" | "openai_compat" | "openai" => "OpenAI-compatible",
        "google" | "gemini" => "Gemini API",
        _ => "Custom API",
    }
}

fn display_host(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_owned()
}

fn provider_monogram_badge(prov: &GatewayProviderSummary, palette: &T3Palette) -> impl IntoElement {
    let hint = format!("{} {} {}", prov.id, prov.display_name(), prov.base_url);
    let brand = BrandIcon::for_provider_or_model(&hint);

    div()
        .w(px(28.0))
        .h(px(28.0))
        .flex_shrink_0()
        .rounded_lg()
        .bg(palette.bg_row_hover)
        .flex()
        .items_center()
        .justify_center()
        .child(render_brand_icon(brand, palette.icon(16.0), palette))
}

/// Flat, native left sub-navigation column shared by Resources, Integrations, and Settings.
/// Includes compact Back-to-Workspace and primary mode links since the left 48px rail was merged into Orca sidebar/status bar.
#[allow(clippy::too_many_arguments)]
fn render_subnav_column<T: Copy + PartialEq + 'static>(
    app_state: &Entity<AppState>,
    locale: crate::i18n::Locale,
    current_mode: PrimaryMode,
    title: &'static str,
    items: &[(T, &'static str)],
    active: T,
    palette: &T3Palette,
    on_select: impl Fn(T, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let st_ws = app_state.clone();
    let st_res = app_state.clone();
    let st_int = app_state.clone();

    v_flex()
        .w(px(228.0))
        .h_full()
        .flex_shrink_0()
        .px_3()
        .py_3()
        .gap_1()
        .bg(palette.bg_sidebar)
        .border_r_1()
        .border_color(palette.border_subtle)
        .child(
            v_flex()
                .pb_2p5()
                .mb_1p5()
                .gap_0p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .id("rail-mode-Workspace")
                        .cursor_pointer()
                        .px_2()
                        .h(px(28.0))
                        .gap_1p5()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_ws.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Workspace;
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::ArrowLeft)
                                .size(palette.icon(13.0))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(t(locale, UiText::BackToWorkspace)),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("rail-mode-Resources")
                        .cursor_pointer()
                        .px_2()
                        .h(px(28.0))
                        .gap_1p5()
                        .items_center()
                        .rounded_md()
                        .bg(if current_mode == PrimaryMode::Resources {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if current_mode == PrimaryMode::Resources {
                                s
                            } else {
                                s.bg(palette.bg_row_hover)
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_res.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Resources;
                                s.scan_local_credentials(cx);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_providers(cx);
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Cpu)
                                .size(palette.icon(13.0))
                                .text_color(if current_mode == PrimaryMode::Resources {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(if current_mode == PrimaryMode::Resources {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                })
                                .child(t(locale, UiText::SidebarNavProviders)),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("rail-mode-Integrations")
                        .cursor_pointer()
                        .px_2()
                        .h(px(28.0))
                        .gap_1p5()
                        .items_center()
                        .rounded_md()
                        .bg(if current_mode == PrimaryMode::Integrations {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if current_mode == PrimaryMode::Integrations {
                                s
                            } else {
                                s.bg(palette.bg_row_hover)
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_int.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Integrations;
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_integrations(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Blocks)
                                .size(palette.icon(13.0))
                                .text_color(if current_mode == PrimaryMode::Integrations {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(if current_mode == PrimaryMode::Integrations {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                })
                                .child(t(locale, UiText::SidebarNavAgents)),
                        )
                        .test_support(),
                ),
        )
        .child(
            div()
                .px_2()
                .pb_1p5()
                .text_size(palette.fonts.micro)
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
                .text_size(palette.fonts.sm)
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
        .pb_1()
        .child(
            div()
                .text_size(palette.fs(15.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .when_some(subtitle, |this, sub| {
            this.child(
                div()
                    .text_size(palette.fs(12.0))
                    .text_color(palette.text_muted)
                    .child(sub.to_owned()),
            )
        })
}

/// Primary `Resources` surface (Providers & Accounts / Models & Routing / Usage & Traffic).
/// Anti-AI UI: flat Master-Detail layout, hairline dividers, plain-text statuses, zero row-level Remove buttons.
pub fn render_resources_view(
    app_state: &Entity<AppState>,
    inputs: WorkspaceViewInputs<'_>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_tab = store.resources_tab;
    let live_gw = store.http_client.gateway_config();
    let live_providers = store.live_providers.clone();
    let selected_pid = store.selected_provider_id.clone();
    let add_open = store.add_provider_open;
    let add_tpl_idx = {
        let clamped = store
            .add_provider_template
            .min(PROVIDER_TEMPLATES.len().saturating_sub(1));
        if PROVIDER_TEMPLATES[clamped].abuse_blocked {
            0
        } else {
            clamped
        }
    };
    let add_protocol = store.add_provider_protocol.clone();
    let add_error = store.add_provider_error.clone();
    let add_submitting = store.add_provider_submitting;
    let detected_creds = store.detected_local_credentials.clone();
    let scanning_creds = store.scanning_local_credentials;
    let importing_cred_id = store.importing_credential_id.clone();
    let confirm_remove_pid = store.provider_confirm_remove_id.clone();
    let test_results = store.provider_test_results.clone();
    let live_subs = store.live_subscriptions.clone();
    let pending_oauth = store.pending_oauth_flow.clone();
    let live_catalog = store.live_model_catalog.clone();
    let live_rules = store.live_rules.clone();
    let dry_run_res = store.live_dry_run_result.clone();
    let dry_run_err = store.live_dry_run_error.clone();
    let live_usage = store.live_usage_report.clone();
    let live_requests = store.live_recent_requests.clone();
    let selected_req_id = store.selected_request_id.clone();
    let live_err = store.live_providers_error.clone();

    let selected_provider = selected_pid
        .as_deref()
        .and_then(|id| live_providers.iter().find(|p| p.id == id))
        .cloned();
    let selected_request = selected_req_id
        .as_deref()
        .and_then(|id| live_requests.iter().find(|r| r.id == id))
        .cloned();

    let st_nav = app_state.clone();
    let st_refresh = app_state.clone();
    let st_toggle_add = app_state.clone();
    let st_create = app_state.clone();
    let st_dry_run = app_state.clone();
    let st_usage_refresh = app_state.clone();

    let name_in = inputs.provider_name.clone();
    let url_in = inputs.provider_url.clone();
    let add_key_in = inputs.add_provider_key.clone();
    let key_in = inputs.provider_key.clone();
    let oauth_code_in = inputs.oauth_code.clone();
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
        .child(render_subnav_column(
            app_state,
            locale,
            PrimaryMode::Resources,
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
        // Main flat content canvas
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .px_8()
                .py_6()
                .overflow_y_scrollbar()
                .id("resources-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(860.0))
                        .gap_5()
                        .child(match active_tab {
                            ResourcesTab::Providers => {
                                let conn_sub = match &live_gw {
                                    Some(_) => t(locale, UiText::ProvidersConnectedSub).to_owned(),
                                    None => t(locale, UiText::ProvidersDisconnectedSub).to_owned(),
                                };
                                let st_start_gw = app_state.clone();
                                let st_scan_creds = app_state.clone();
                                let st_import_all = app_state.clone();
                                let st_cancel_add = app_state.clone();
                                let gw_disconnected = live_gw.is_none();
                                let tpl_name_in = name_in.clone();
                                let tpl_url_in = url_in.clone();
                                let tpl_key_in = add_key_in.clone();
                                let create_name_in = name_in.clone();
                                let create_url_in = url_in.clone();
                                let create_key_in = add_key_in.clone();
                                let existing_provider_ids: std::collections::HashSet<String> =
                                    live_providers.iter().map(|p| p.id.clone()).collect();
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
                                                        t(locale, UiText::ProvidersTitle),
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
                                                            Button::new("res-prov-start-daemon")
                                                                .primary()
                                                                .small()
                                                                .label(t(locale, UiText::ProvidersStartDaemon))
                                                                .on_click(move |_, _, cx| {
                                                                    st_start_gw.update(cx, |s, cx| {
                                                                        s.start_or_connect_qioqiod(cx);
                                                                    });
                                                                }),
                                                        )
                                                    })
                                                    .child(
                                                        Button::new("res-prov-scan-creds")
                                                            .outline()
                                                            .small()
                                                            .disabled(scanning_creds)
                                                            .label(if scanning_creds {
                                                                t(locale, UiText::ProvidersScanning)
                                                            } else {
                                                                t(locale, UiText::ProvidersScanCredentials)
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                st_scan_creds.update(cx, |s, cx| {
                                                                    s.scan_local_credentials(cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("res-prov-refresh")
                                                            .outline()
                                                            .small()
                                                            .label(t(locale, UiText::ProvidersRefresh))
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
                                                    .when(!add_open, |row| {
                                                        row.child(
                                                            Button::new("res-prov-add-toggle")
                                                                .primary()
                                                                .small()
                                                                .label(t(locale, UiText::ProvidersAddProvider))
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
                                                                    st_toggle_add.update(cx, |s, cx| {
                                                                        s.store.add_provider_open = true;
                                                                        s.store.add_provider_template = 0;
                                                                        s.store.add_provider_protocol =
                                                                            tpl.protocol.to_owned();
                                                                        s.store.add_provider_error = None;
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                        )
                                                    }),
                                            ),
                                    )
                                    // Detected local compliant credentials strip (env vars, ~/.qioqio/credentials.toml, local Ollama/LM Studio)
                                    .when(!detected_creds.is_empty(), |col| {
                                        col.child(
                                            v_flex()
                                                .id("res-detected-creds-section")
                                                .w_full()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .p_3p5()
                                                .gap_2p5()
                                                .rounded_xl()
                                                .bg(palette.bg_surface)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_3()
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .gap(px(1.0))
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fonts.sm)
                                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                                        .text_color(palette.text_primary)
                                                                        .child(format!(
                                                                            "{} ({})",
                                                                            t(locale, UiText::ProvidersDetectedTitle),
                                                                            detected_creds.len()
                                                                        )),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(t(locale, UiText::ProvidersDetectedSub)),
                                                                ),
                                                        )
                                                        .when(unimported_count > 1, |hdr| {
                                                            hdr.child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .child(
                                                                        Button::new("res-import-all-creds")
                                                                            .outline()
                                                                            .xsmall()
                                                                            .label(format!(
                                                                                "{} ({unimported_count})",
                                                                                t(locale, UiText::ProvidersImportAll)
                                                                            ))
                                                                            .on_click(move |_, _, cx| {
                                                                                st_import_all.update(cx, |s, cx| {
                                                                                    s.import_all_detected_credentials(cx);
                                                                                });
                                                                            }),
                                                                    ),
                                                            )
                                                        }),
                                                )
                                                .children(detected_creds.iter().map(|cred| {
                                                    let already_imported = existing_ready_ids
                                                        .contains(&cred.provider_id);
                                                    let is_busy = importing_cred_id.as_deref()
                                                        == Some(cred.provider_id.as_str());
                                                    let cred_clone = cred.clone();
                                                    let st_imp = app_state.clone();
                                                    let brand = BrandIcon::for_provider_or_model(
                                                        &format!(
                                                            "{} {}",
                                                            cred.provider_id, cred.display_name
                                                        ),
                                                    );
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .py_2()
                                                        .gap_3()
                                                        .items_center()
                                                        .justify_between()
                                                        .border_t_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_2p5()
                                                                .min_w_0()
                                                                .flex_1()
                                                                .overflow_hidden()
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .child(render_brand_icon(
                                                                            brand,
                                                                            palette.icon(16.0),
                                                                            palette,
                                                                        )),
                                                                )
                                                                .child(
                                                                    v_flex()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .gap(px(1.0))
                                                                        .child(
                                                                            h_flex()
                                                                                .items_center()
                                                                                .gap_2()
                                                                                .child(
                                                                                    div()
                                                                                        .text_size(palette.fonts.sm)
                                                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                                        .text_color(palette.text_primary)
                                                                                        .child(cred.display_name.clone()),
                                                                                )
                                                                                .child(
                                                                                    div()
                                                                                        .px_1p5()
                                                                                        .py(px(1.0))
                                                                                        .rounded_md()
                                                                                        .bg(if cred.kind == DetectedCredentialKind::OAuthSubscription {
                                                                                            palette.accent_soft
                                                                                        } else {
                                                                                            palette.bg_row_hover
                                                                                        })
                                                                                        .text_size(palette.fs(10.5))
                                                                                        .text_color(if cred.kind == DetectedCredentialKind::OAuthSubscription {
                                                                                            palette.accent
                                                                                        } else {
                                                                                            palette.text_secondary
                                                                                        })
                                                                                        .child(cred.kind.badge_label()),
                                                                                )
                                                                                .child(
                                                                                    div()
                                                                                        .text_size(palette.fs(11.0))
                                                                                        .text_color(palette.text_muted)
                                                                                        .child(cred.masked_key.clone()),
                                                                                ),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_size(palette.fs(11.0))
                                                                                .text_color(palette.text_muted)
                                                                                .truncate()
                                                                                .child(format!(
                                                                                    "{} · {}",
                                                                                    cred.source_label, cred.base_url
                                                                                )),
                                                                        ),
                                                                ),
                                                        )
                                                        .child(div().flex_shrink_0().child(if already_imported {
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .px_2()
                                                                .child(
                                                                    Icon::new(LucideIcon::Check)
                                                                        .size(palette.icon(12.5))
                                                                        .text_color(palette.success),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.success)
                                                                        .child(t(locale, UiText::ProvidersImported)),
                                                                )
                                                                .into_any_element()
                                                        } else {
                                                            Button::new(ElementId::Name(
                                                                format!(
                                                                    "res-import-cred-{}",
                                                                    cred.provider_id
                                                                )
                                                                .into(),
                                                            ))
                                                            .outline()
                                                            .xsmall()
                                                            .disabled(is_busy)
                                                            .label(if is_busy {
                                                                t(locale, UiText::ProvidersImporting)
                                                            } else if cred.kind == DetectedCredentialKind::OAuthSubscription {
                                                                t(locale, UiText::ProvidersImportOAuth)
                                                            } else if cred.local {
                                                                t(locale, UiText::ProvidersConnectLocal)
                                                            } else {
                                                                t(locale, UiText::ProvidersImportKeychain)
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                let c = cred_clone.clone();
                                                                st_imp.update(cx, |s, cx| {
                                                                    s.import_detected_credential(c, cx);
                                                                });
                                                            })
                                                            .into_any_element()
                                                        }))
                                                }))
                                                .test_support(),
                                        )
                                    })
                                    // One-step multi-provider creation panel (Name + Protocol + URL + API Key)
                                    .when(add_open, |col| {
                                        let tpl = &PROVIDER_TEMPLATES[add_tpl_idx];
                                        let is_local = tpl.local;
                                        let fallback_id = tpl.id.to_owned();
                                        let fallback_name = tpl.name.to_owned();
                                        let fallback_url = tpl.base_url.to_owned();
                                        let current_proto = if add_protocol.trim().is_empty() {
                                            tpl.protocol.to_owned()
                                        } else {
                                            add_protocol.clone()
                                        };
                                        let submit_proto = current_proto.clone();
                                        let protocols: &[(&str, &str)] = &[
                                            ("openai-compat", "OpenAI Compat"),
                                            ("anthropic", "Anthropic"),
                                            ("gemini", "Gemini"),
                                        ];
                                        col.child(
                                            v_flex()
                                                .id("add-prov-panel")
                                                .p_4()
                                                .gap_3p5()
                                                .rounded_xl()
                                                .bg(palette.bg_surface)
                                                .border_1()
                                                .border_color(palette.border)
                                                // Row 1: Template selector chips
                                                .child(
                                                    h_flex()
                                                        .flex_wrap()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .children(
                                                            PROVIDER_TEMPLATES.iter().enumerate().map(
                                                                |(idx, t)| {
                                                                    let tpl_brand = BrandIcon::for_provider_or_model(&format!(
                                                                        "{} {}",
                                                                        t.id, t.label
                                                                    ));
                                                                    if t.abuse_blocked {
                                                                        return h_flex()
                                                                            .id(ElementId::Name(
                                                                                format!("add-prov-tpl-{}", t.id).into(),
                                                                            ))
                                                                            .items_center()
                                                                            .gap_1p5()
                                                                            .cursor_not_allowed()
                                                                            .opacity(0.45)
                                                                            .px_2p5()
                                                                            .py_1()
                                                                            .rounded_md()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_muted)
                                                                            .tooltip(|window, cx| {
                                                                                Tooltip::new(ANTI_ABUSE_TOOLTIP)
                                                                                    .build(window, cx)
                                                                            })
                                                                            .child(render_brand_icon(
                                                                                tpl_brand,
                                                                                palette.icon(13.5),
                                                                                palette,
                                                                            ))
                                                                            .child(t.label)
                                                                            .test_support()
                                                                            .into_any_element();
                                                                    }
                                                                    let active = idx == add_tpl_idx;
                                                                    let already_configured =
                                                                        existing_provider_ids.contains(t.id);
                                                                    let st_t = app_state.clone();
                                                                    let n_in = name_in.clone();
                                                                    let u_in = url_in.clone();
                                                                    let t_name = t.name;
                                                                    let t_url = t.base_url;
                                                                    let t_proto = t.protocol;
                                                                    h_flex()
                                                                        .id(ElementId::Name(
                                                                            format!("add-prov-tpl-{}", t.id).into(),
                                                                        ))
                                                                        .items_center()
                                                                        .gap_1p5()
                                                                        .cursor_pointer()
                                                                        .px_2p5()
                                                                        .py_1()
                                                                        .rounded_md()
                                                                        .text_size(palette.fs(12.0))
                                                                        .bg(if active {
                                                                            palette.bg_row_active
                                                                        } else {
                                                                            gpui_kit::transparent_black()
                                                                        })
                                                                        .text_color(if active {
                                                                            palette.text_primary
                                                                        } else {
                                                                            palette.text_muted
                                                                        })
                                                                        .hover(|s| s.bg(palette.bg_row_hover))
                                                                        .on_click(move |_, window, cx| {
                                                                            n_in.update(cx, |i, cx| {
                                                                                i.set_value(t_name, window, cx);
                                                                            });
                                                                            u_in.update(cx, |i, cx| {
                                                                                i.set_value(t_url, window, cx);
                                                                            });
                                                                            st_t.update(cx, |s, cx| {
                                                                                s.store.add_provider_template = idx;
                                                                                s.store.add_provider_protocol =
                                                                                    t_proto.to_owned();
                                                                                s.store.add_provider_error = None;
                                                                                cx.notify();
                                                                            });
                                                                        })
                                                                        .child(render_brand_icon(
                                                                            tpl_brand,
                                                                            palette.icon(13.5),
                                                                            palette,
                                                                        ))
                                                                        .child(t.label)
                                                                        .when(already_configured, |chip| {
                                                                            chip.child(
                                                                                div()
                                                                                    .size(px(5.5))
                                                                                    .rounded_full()
                                                                                    .bg(palette.success),
                                                                            )
                                                                        })
                                                                        .test_support()
                                                                        .into_any_element()
                                                                },
                                                            ),
                                                        ),
                                                )
                                                // Row 2: Display Name + API Base URL
                                                .child(
                                                    h_flex()
                                                        .gap_3()
                                                        .items_end()
                                                        .child(
                                                            v_flex()
                                                                .w(px(210.0))
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(t(locale, UiText::ProvidersDisplayName)),
                                                                )
                                                                .child(Input::new(&name_in).small()),
                                                        )
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(t(locale, UiText::ProvidersBaseUrl)),
                                                                )
                                                                .child(Input::new(&url_in).small()),
                                                        ),
                                                )
                                                // Row 3: Protocol selector + API Key (one-step Keychain save)
                                                .child(
                                                    h_flex()
                                                        .gap_3()
                                                        .items_end()
                                                        .child(
                                                            v_flex()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(t(locale, UiText::ProvidersProtocol)),
                                                                )
                                                                .child(
                                                                    h_flex()
                                                                        .gap_1()
                                                                        .children(protocols.iter().map(
                                                                            |(proto_val, proto_lbl)| {
                                                                                let is_sel =
                                                                                    current_proto == *proto_val;
                                                                                let st_p = app_state.clone();
                                                                                let pv = (*proto_val).to_owned();
                                                                                Button::new(ElementId::Name(
                                                                                    format!(
                                                                                        "add-prov-proto-{proto_val}"
                                                                                    )
                                                                                    .into(),
                                                                                ))
                                                                                .outline()
                                                                                .xsmall()
                                                                                .when(is_sel, |b| {
                                                                                    b.bg(palette.bg_row_active)
                                                                                })
                                                                                .label(*proto_lbl)
                                                                                .on_click(move |_, _, cx| {
                                                                                    let next = pv.clone();
                                                                                    st_p.update(cx, |s, cx| {
                                                                                        s.store.add_provider_protocol =
                                                                                            next;
                                                                                        cx.notify();
                                                                                    });
                                                                                })
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(if is_local {
                                                                            t(locale, UiText::ProvidersApiKeyOptional)
                                                                        } else {
                                                                            t(locale, UiText::ProvidersApiKeyKeychain)
                                                                        }),
                                                                )
                                                                .child(Input::new(&add_key_in).small()),
                                                        ),
                                                )
                                                // Inline validation / server error feedback (never silent!)
                                                .when_some(add_error.clone(), |panel, err_msg| {
                                                    panel.child(
                                                        h_flex()
                                                            .id("add-prov-error")
                                                            .px_2p5()
                                                            .py_1p5()
                                                            .gap_2()
                                                            .items_center()
                                                            .rounded_lg()
                                                            .bg(palette.danger_soft)
                                                            .child(
                                                                Icon::new(LucideIcon::CircleAlert)
                                                                    .size(palette.icon(13.5))
                                                                    .text_color(palette.danger),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fonts.xs)
                                                                    .text_color(palette.danger)
                                                                    .child(err_msg),
                                                            )
                                                            .test_support(),
                                                    )
                                                })
                                                // Footer actions: Cancel (ghost) + Create & Save (single primary CTA)
                                                .child(
                                                    h_flex()
                                                        .pt_1()
                                                        .gap_2()
                                                        .items_center()
                                                        .justify_end()
                                                        .child(
                                                            Button::new("add-prov-cancel")
                                                                .ghost()
                                                                .small()
                                                                .disabled(add_submitting)
                                                                .label("Cancel")
                                                                .on_click(move |_, _, cx| {
                                                                    st_cancel_add.update(cx, |s, cx| {
                                                                        s.store.add_provider_open = false;
                                                                        s.store.add_provider_error = None;
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                        )
                                                        .child(
                                                            Button::new("add-prov-submit")
                                                                .primary()
                                                                .small()
                                                                .disabled(add_submitting)
                                                                .label(if add_submitting {
                                                                    "Saving…"
                                                                } else {
                                                                    "Create & Save"
                                                                })
                                                                .on_click(move |_, window, cx| {
                                                                    let raw_name = create_name_in
                                                                        .read(cx)
                                                                        .value()
                                                                        .to_string();
                                                                    let raw_url = create_url_in
                                                                        .read(cx)
                                                                        .value()
                                                                        .to_string();
                                                                    let raw_key = create_key_in
                                                                        .read(cx)
                                                                        .value()
                                                                        .to_string();

                                                                    // If opened from an external jump (e.g. ErrorBanner) where
                                                                    // inputs were still empty, fall back cleanly to active template.
                                                                    let effective_url = if raw_url.trim().is_empty() {
                                                                        fallback_url.clone()
                                                                    } else {
                                                                        raw_url.trim().to_owned()
                                                                    };
                                                                    if effective_url.is_empty()
                                                                        || (!effective_url.starts_with("http://")
                                                                            && !effective_url.starts_with("https://"))
                                                                    {
                                                                        st_create.update(cx, |s, cx| {
                                                                            s.store.add_provider_error = Some(
                                                                                "Please enter a valid API Base URL starting with http:// or https://"
                                                                                    .to_owned(),
                                                                            );
                                                                            cx.notify();
                                                                        });
                                                                        return;
                                                                    }

                                                                    let clean_name = if raw_name.trim().is_empty() {
                                                                        fallback_name.clone()
                                                                    } else {
                                                                        raw_name.trim().to_owned()
                                                                    };
                                                                    let id = slugify_provider_id(
                                                                        &clean_name,
                                                                        &fallback_id,
                                                                    );
                                                                    let key_opt = (!raw_key.trim().is_empty())
                                                                        .then(|| raw_key.trim().to_owned());
                                                                    if key_opt.is_some() {
                                                                        create_key_in.update(cx, |i, cx| {
                                                                            i.set_value("", window, cx);
                                                                        });
                                                                    }
                                                                    let req = CreateGatewayProviderRequest {
                                                                        id,
                                                                        name: clean_name,
                                                                        base_url: effective_url,
                                                                        protocol: submit_proto.clone(),
                                                                        local: is_local,
                                                                    };
                                                                    st_create.update(cx, |s, cx| {
                                                                        s.create_gateway_provider_with_key(
                                                                            req,
                                                                            key_opt,
                                                                            true,
                                                                            cx,
                                                                        );
                                                                    });
                                                                }),
                                                        ),
                                                )
                                                .test_support(),
                                        )
                                    })
                                    .children(live_err.map(|err| {
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.danger)
                                            .child(err)
                                    }))
                                    // Clean flat Provider list (click row to inspect; zero row-level Remove buttons)
                                    .child(
                                        v_flex()
                                            .border_t_1()
                                            .border_color(palette.border_subtle)
                                            .when(live_providers.is_empty() && !add_open, |this| {
                                                this.child(
                                                    div()
                                                        .py_6()
                                                        .text_size(palette.fs(13.0))
                                                        .text_color(palette.text_muted)
                                                        .child("No providers configured yet. Click Add Provider or Scan Credentials to register a model endpoint."),
                                                )
                                            })
                                            .children(live_providers.iter().map(|prov| {
                                                let pid = prov.id.clone();
                                                let is_selected = selected_pid.as_deref() == Some(prov.id.as_str());
                                                let st_sel = app_state.clone();
                                                let (dot_color, status_text) = if !prov.enabled {
                                                    (palette.text_muted, "Disabled".to_owned())
                                                } else if prov.health.eq_ignore_ascii_case("down") {
                                                    (palette.danger, "Unreachable".to_owned())
                                                } else if prov.key_stored {
                                                    let latency = prov
                                                        .p50
                                                        .map(|ms| format!(" · {:.0} ms", ms))
                                                        .unwrap_or_default();
                                                    (palette.success, format!("Keychain ready{latency}"))
                                                } else if prov.is_local() {
                                                    (palette.success, "Local · No key needed".to_owned())
                                                } else {
                                                    (palette.warning, "API key needed".to_owned())
                                                };

                                                h_flex()
                                                    .id(ElementId::Name(format!("res-prov-row-{}", prov.id).into()))
                                                    .cursor_pointer()
                                                    .px_2p5()
                                                    .py_3()
                                                    .gap_3()
                                                    .items_center()
                                                    .justify_between()
                                                    .rounded_md()
                                                    .bg(if is_selected {
                                                        palette.bg_row_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| {
                                                        if is_selected {
                                                            s
                                                        } else {
                                                            s.bg(palette.bg_row_hover)
                                                        }
                                                    })
                                                    .border_b_1()
                                                    .border_color(palette.border_subtle)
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
                                                            .gap_3()
                                                            .items_center()
                                                            .min_w_0()
                                                            .child(provider_monogram_badge(prov, palette))
                                                            .child(
                                                                v_flex()
                                                                    .gap_0p5()
                                                                    .min_w_0()
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(13.5))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(prov.display_name().to_owned()),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(format!(
                                                                                "{} · {}",
                                                                                friendly_protocol(&prov.protocol),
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
                                                            .child(
                                                                div()
                                                                    .w(px(6.0))
                                                                    .h(px(6.0))
                                                                    .rounded_full()
                                                                    .bg(dot_color),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(12.0))
                                                                    .text_color(palette.text_secondary)
                                                                    .child(status_text),
                                                            )
                                                            .child(
                                                                Icon::new(LucideIcon::ChevronRight)
                                                                    .size(palette.icon(13.0))
                                                                    .text_color(palette.text_muted),
                                                            ),
                                                    )
                                            })),
                                    )
                                    // Subscription Accounts (OAuth Login + real data from GET /api/subscriptions)
                                    .child({
                                        let st_codex_dev = app_state.clone();
                                        let st_codex_pkce = app_state.clone();
                                        let st_claude_pkce = app_state.clone();
                                        let st_oauth_complete = app_state.clone();
                                        let st_oauth_cancel = app_state.clone();
                                        let st_oauth_copy = app_state.clone();
                                        let oauth_in_submit = oauth_code_in.clone();
                                        let oauth_in_render = oauth_code_in.clone();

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
                                                            .min_w_0()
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
                                                                Button::new("res-oauth-codex-device")
                                                                    .outline()
                                                                    .xsmall()
                                                                    .label(t(locale, UiText::ProvidersOAuthCodexDevice))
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
                                                                Button::new("res-oauth-codex-pkce")
                                                                    .outline()
                                                                    .xsmall()
                                                                    .label(t(locale, UiText::ProvidersOAuthCodexBrowser))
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
                                                                Button::new("res-oauth-claude-pkce")
                                                                    .outline()
                                                                    .xsmall()
                                                                    .label(t(locale, UiText::ProvidersOAuthClaude))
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
                                            .when_some(pending_oauth.clone(), |col, flow| {
                                                let is_device = flow.auth_method == "device_auth";
                                                let link_url = flow
                                                    .authorize_url
                                                    .clone()
                                                    .or_else(|| flow.verification_uri.clone());
                                                let copy_url_val = link_url.clone().unwrap_or_default();
                                                col.child(
                                                    v_flex()
                                                        .id("res-oauth-flow-panel")
                                                        .p_3p5()
                                                        .gap_2p5()
                                                        .rounded_xl()
                                                        .bg(palette.bg_surface)
                                                        .border_1()
                                                        .border_color(palette.border)
                                                        .child(
                                                            h_flex()
                                                                .justify_between()
                                                                .items_center()
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fonts.sm)
                                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                                        .text_color(palette.text_primary)
                                                                        .child(format!(
                                                                            "Connecting {} ({})",
                                                                            flow.label, flow.auth_method
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new("res-oauth-cancel")
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .label("Cancel")
                                                                        .on_click(move |_, _, cx| {
                                                                            st_oauth_cancel.update(cx, |s, cx| {
                                                                                s.store.pending_oauth_flow = None;
                                                                                cx.notify();
                                                                            });
                                                                        }),
                                                                ),
                                                        )
                                                        .when_some(flow.user_code.clone(), |p, code| {
                                                            p.child(
                                                                h_flex()
                                                                    .gap_2()
                                                                    .items_center()
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_secondary)
                                                                            .child("Device Code:"),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .px_2p5()
                                                                            .py_1()
                                                                            .rounded_md()
                                                                            .bg(palette.accent_soft)
                                                                            .text_size(palette.fonts.sm)
                                                                            .font_weight(gpui_kit::FontWeight::BOLD)
                                                                            .text_color(palette.accent)
                                                                            .child(code),
                                                                    ),
                                                            )
                                                        })
                                                        .when_some(link_url, |p, url| {
                                                            p.child(
                                                                h_flex()
                                                                    .gap_2()
                                                                    .items_center()
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .text_size(palette.fs(11.5))
                                                                            .text_color(palette.text_muted)
                                                                            .child(url),
                                                                    )
                                                                    .child(
                                                                        Button::new("res-oauth-copy-url")
                                                                            .outline()
                                                                            .xsmall()
                                                                            .label("Copy URL")
                                                                            .on_click(move |_, _, cx| {
                                                                                cx.write_to_clipboard(
                                                                                    ClipboardItem::new_string(copy_url_val.clone()),
                                                                                );
                                                                                st_oauth_copy.update(cx, |s, cx| {
                                                                                    s.store.push_toast(
                                                                                        ToastLevel::Info,
                                                                                        "Copied OAuth URL to clipboard",
                                                                                        None,
                                                                                    );
                                                                                    cx.notify();
                                                                                });
                                                                            }),
                                                                    ),
                                                            )
                                                        })
                                                        .when(!is_device, |p| {
                                                            p.child(Input::new(&oauth_in_render).small())
                                                        })
                                                        .when_some(flow.error.clone(), |p, err| {
                                                            p.child(
                                                                div()
                                                                    .text_size(palette.fs(11.5))
                                                                    .text_color(palette.danger)
                                                                    .child(err),
                                                            )
                                                        })
                                                        .child(
                                                            h_flex()
                                                                .justify_end()
                                                                .child(
                                                                    Button::new("res-oauth-complete")
                                                                        .primary()
                                                                        .small()
                                                                        .disabled(flow.busy)
                                                                        .label(if flow.busy {
                                                                            "Completing…"
                                                                        } else if is_device {
                                                                            "Poll Device Status"
                                                                        } else {
                                                                            "Complete OAuth Login"
                                                                        })
                                                                        .on_click(move |_, _, cx| {
                                                                            let raw = oauth_in_submit
                                                                                .read(cx)
                                                                                .value()
                                                                                .to_string();
                                                                            st_oauth_complete.update(cx, |s, cx| {
                                                                                s.complete_oauth_login(raw, cx);
                                                                            });
                                                                        }),
                                                                ),
                                                        )
                                                        .test_support(),
                                                )
                                            })
                                            .when(live_subs.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .text_size(palette.fs(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child("No OAuth or subscription accounts connected yet. Use the buttons above or import detected ~/.codex / ~/.claude credentials."),
                                                )
                                            })
                                            .children(live_subs.into_iter().map(|sub| {
                                                let sub_id_ref = sub.id.clone();
                                                let sub_id_mod = sub.id.clone();
                                                let sub_id_del = sub.id.clone();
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
                                                                            .text_size(palette.fs(13.0))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(sub.label),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(11.0))
                                                                            .text_color(palette.success)
                                                                            .child(format!("{:?}", sub.auth_status)),
                                                                    )
                                                                    .when(model_cnt > 0, |r| {
                                                                        r.child(
                                                                            div()
                                                                                .text_size(palette.fs(11.0))
                                                                                .text_color(palette.text_muted)
                                                                                .child(format!("{model_cnt} models")),
                                                                        )
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(11.5))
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
                                                                Button::new(ElementId::Name(
                                                                    format!("res-sub-models-{}", sub_id_mod).into(),
                                                                ))
                                                                .outline()
                                                                .xsmall()
                                                                .label("Models")
                                                                .on_click(move |_, _, cx| {
                                                                    let id = sub_id_mod.clone();
                                                                    st_sub_mod.update(cx, |s, cx| {
                                                                        s.discover_subscription_models_action(id, cx);
                                                                    });
                                                                }),
                                                            )
                                                            .child(
                                                                Button::new(ElementId::Name(
                                                                    format!("res-sub-refresh-{}", sub_id_ref).into(),
                                                                ))
                                                                .outline()
                                                                .xsmall()
                                                                .label("Refresh")
                                                                .on_click(move |_, _, cx| {
                                                                    let id = sub_id_ref.clone();
                                                                    st_sub_ref.update(cx, |s, cx| {
                                                                        s.refresh_subscription_account(id, cx);
                                                                    });
                                                                }),
                                                            )
                                                            .child(
                                                                Button::new(ElementId::Name(
                                                                    format!("res-sub-del-{}", sub_id_del).into(),
                                                                ))
                                                                .ghost()
                                                                .xsmall()
                                                                .label("Remove")
                                                                .on_click(move |_, _, cx| {
                                                                    let id = sub_id_del.clone();
                                                                    st_sub_del.update(cx, |s, cx| {
                                                                        s.delete_subscription_account(id, cx);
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
                                        let st_copy_oai = app_state.clone();
                                        let st_copy_ant = app_state.clone();
                                        let st_copy_curl = app_state.clone();

                                        v_flex()
                                            .id("res-local-proxy-panel")
                                            .w_full()
                                            .min_w_0()
                                            .p_3p5()
                                            .gap_2p5()
                                            .rounded_xl()
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .child(
                                                v_flex()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(13.0))
                                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                            .text_color(palette.text_primary)
                                                            .child(t(locale, UiText::ProvidersLocalProxyTitle)),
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
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_secondary)
                                                            .child(format!(
                                                                "OpenAI API:     {proxy_base}/v1   (/chat/completions, /responses, /models)"
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_secondary)
                                                            .child(format!(
                                                                "Anthropic API:  {proxy_base}      (/v1/messages)"
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .flex_wrap()
                                                    .child(
                                                        Button::new("res-proxy-copy-openai")
                                                            .outline()
                                                            .xsmall()
                                                            .label(t(locale, UiText::ProvidersProxyCopyOpenAi))
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(openai_env.clone()),
                                                                );
                                                                st_copy_oai.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Success,
                                                                        "Copied OpenAI proxy env vars",
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("res-proxy-copy-anthropic")
                                                            .outline()
                                                            .xsmall()
                                                            .label(t(locale, UiText::ProvidersProxyCopyAnthropic))
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(anthropic_env.clone()),
                                                                );
                                                                st_copy_ant.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Success,
                                                                        "Copied Anthropic proxy env vars",
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("res-proxy-copy-curl")
                                                            .ghost()
                                                            .xsmall()
                                                            .label(t(locale, UiText::ProvidersProxyCopyCurl))
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(curl_cmd.clone()),
                                                                );
                                                                st_copy_curl.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        "Copied curl test command",
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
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
                                                    .opacity(0.55)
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
                                                                    .text_size(palette.fs(12.0))
                                                                    .text_color(palette.text_muted)
                                                                    .child(ch.official_reason),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .child(
                                                                Button::new(ElementId::Name(
                                                                    format!("res-blocked-btn-{}", ch.id)
                                                                        .into(),
                                                                ))
                                                                .outline()
                                                                .small()
                                                                .disabled(true)
                                                                .label("Disabled"),
                                                            ),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                            ResourcesTab::Routing => {
                                let dry_in_run = dry_in.clone();
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        "Models & Routing",
                                        Some("Single ordered rule list and live policy dry-run shared across Workspace and Gateway."),
                                        palette,
                                    ))
                                    // Live Route Dry-Run tester (POST /api/rules/dry-run)
                                    .child(
                                        v_flex()
                                            .py_3p5()
                                            .gap_2p5()
                                            .border_t_1()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .child(
                                                div()
                                                    .text_size(palette.fs(12.5))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child("Route Dry-Run"),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .w(px(280.0))
                                                            .child(Input::new(&dry_in).small()),
                                                    )
                                                    .child(
                                                        Button::new("res-dry-run-btn")
                                                            .outline()
                                                            .small()
                                                            .label("Test Route")
                                                            .on_click(move |_, _, cx| {
                                                                let raw = dry_in_run.read(cx).value().to_string();
                                                                let model = if raw.trim().is_empty() {
                                                                    "claude-sonnet-4-5".to_owned()
                                                                } else {
                                                                    raw.trim().to_owned()
                                                                };
                                                                st_dry_run.update(cx, |s, cx| {
                                                                    s.run_gateway_dry_run(model, cx);
                                                                });
                                                            }),
                                                    ),
                                            )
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
                                                    .unwrap_or_else(|| "default".into());
                                                let target_lbl = dec
                                                    .provider
                                                    .unwrap_or_else(|| "direct".into());
                                                let model_lbl = dec
                                                    .actual_model
                                                    .or(dec.original_model)
                                                    .unwrap_or_else(|| "unchanged".into());
                                                col.child(
                                                    div()
                                                        .text_size(palette.fs(12.0))
                                                        .text_color(palette.text_secondary)
                                                        .child(format!(
                                                            "Decision: {} · Rule: {} · Target: {} ({}) — {}",
                                                            dec.decision,
                                                            rule_lbl,
                                                            target_lbl,
                                                            model_lbl,
                                                            dec.reason
                                                        )),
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
                                                    .child(format!("Routing Rules ({})", live_rules.len())),
                                            )
                                            .when(live_rules.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(13.0))
                                                        .text_color(palette.text_muted)
                                                        .child("No routing rules loaded from qioqiod."),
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
                                                                    .child(format!(
                                                                        "{} · {} hits (24h)",
                                                                        rule.id, rule.hits24h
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
                                                    .context_menu(move |menu, _, _| {
                                                        let st_t = st_ctx.clone();
                                                        let st_c = st_ctx.clone();
                                                        let st_d = st_ctx.clone();
                                                        let id_t = rid_ctx.clone();
                                                        let id_c = rid_ctx.clone();
                                                        let id_d = rid_ctx.clone();
                                                        let mut m = menu
                                                            .item(
                                                                PopupMenuItem::new(if enabled {
                                                                    "Disable rule"
                                                                } else {
                                                                    "Enable rule"
                                                                })
                                                                .disabled(is_default)
                                                                .on_click(move |_, _, cx| {
                                                                    let id = id_t.clone();
                                                                    st_t.update(cx, |s, cx| {
                                                                        s.toggle_gateway_rule(
                                                                            id, !enabled, cx,
                                                                        );
                                                                    });
                                                                }),
                                                            )
                                                            .item(
                                                                PopupMenuItem::new("Copy rule ID")
                                                                    .icon(Icon::new(LucideIcon::Copy))
                                                                    .on_click(move |_, _, cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                id_c.clone(),
                                                                            ),
                                                                        );
                                                                        st_c.update(cx, |s, cx| {
                                                                            s.store.push_toast(
                                                                                ToastLevel::Info,
                                                                                "Copied rule ID",
                                                                                None,
                                                                            );
                                                                            cx.notify();
                                                                        });
                                                                    }),
                                                            );
                                                        if !is_default {
                                                            m = m.separator().item(
                                                                PopupMenuItem::new("Delete rule")
                                                                    .icon(Icon::new(
                                                                        LucideIcon::Trash,
                                                                    ))
                                                                    .on_click(move |_, _, cx| {
                                                                        let id = id_d.clone();
                                                                        st_d.update(cx, |s, cx| {
                                                                            s.delete_gateway_rule(
                                                                                id, cx,
                                                                            );
                                                                        });
                                                                    }),
                                                            );
                                                        }
                                                        m
                                                    })
                                            })),
                                    )
                                    // Canonical Model Catalog (from GET /api/models/catalog)
                                    .when(!live_catalog.is_empty(), |col| {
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
                                                        .child(format!(
                                                            "Model Catalog ({})",
                                                            live_catalog.len()
                                                        )),
                                                )
                                                .children(live_catalog.into_iter().take(20).map(|m| {
                                                    let title = if m.label.trim().is_empty() {
                                                        m.id.clone()
                                                    } else {
                                                        m.label.clone()
                                                    };
                                                    let provs = if m.providers.is_empty() {
                                                        "unassigned".to_owned()
                                                    } else {
                                                        m.providers.join(", ")
                                                    };
                                                    let ctx = if m.context.trim().is_empty() {
                                                        "context unreported".to_owned()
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
                                                })),
                                        )
                                    })
                                    .into_any_element()
                            }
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
                                let coverage = live_usage
                                    .as_ref()
                                    .and_then(|r| r.coverage.as_ref())
                                    .map(|c| {
                                        format!(
                                            "Priced {} of {} requests (unpriced calls are never fabricated).",
                                            c.priced_requests, c.total_requests
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        "Live Gateway usage telemetry. Unknown prices remain unreported."
                                            .to_owned()
                                    });
                                v_flex()
                                    .gap_5()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(flat_section_heading(
                                                "Usage & Traffic",
                                                Some(&coverage),
                                                palette,
                                            ))
                                            .child(
                                                Button::new("res-usage-refresh")
                                                    .outline()
                                                    .small()
                                                    .label("Refresh")
                                                    .on_click(move |_, _, cx| {
                                                        st_usage_refresh.update(cx, |s, cx| {
                                                            s.refresh_gateway_providers(cx);
                                                        });
                                                    }),
                                            ),
                                    )
                                    // Plain flat summary row (no boxes/charts)
                                    .child(
                                        h_flex()
                                            .py_3p5()
                                            .gap_8()
                                            .border_t_1()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .child(metric_col("Requests", &reqs.to_string(), palette))
                                            .child(metric_col("Input tokens", &tin.to_string(), palette))
                                            .child(metric_col("Output tokens", &tout.to_string(), palette))
                                            .child(metric_col("Errors", &errs.to_string(), palette)),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(format!(
                                                        "Recent Requests ({})",
                                                        live_requests.len()
                                                    )),
                                            )
                                            .when(live_requests.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("No Gateway requests recorded yet."),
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
                                                    .unwrap_or("unknown");
                                                let prov = if req.provider.trim().is_empty() {
                                                    "direct"
                                                } else {
                                                    req.provider.as_str()
                                                };
                                                let status = format!("{:?}", req.status);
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
                                                            .text_size(palette.fs(13.0))
                                                            .text_color(palette.text_primary)
                                                            .child(format!("{model} · {prov}")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_muted)
                                                            .child(format!("HTTP {status} · {lat}")),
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
                let confirm_remove = confirm_remove_pid.as_deref() == Some(prov.id.as_str());
                row.child(render_provider_inspector(
                    app_state,
                    prov,
                    &key_in,
                    test_res,
                    confirm_remove,
                    palette,
                ))
            })
        })
        // Right Request Detail Inspector (when a request row is clicked on Usage tab)
        .when(active_tab == ResourcesTab::Usage, |row| {
            row.when_some(selected_request, |row, req| {
                let st_close = app_state.clone();
                row.child(
                    v_flex()
                        .w(px(340.0))
                        .h_full()
                        .flex_shrink_0()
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
                                        .child("Request Detail"),
                                )
                                .child(
                                    Button::new("res-req-close")
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(LucideIcon::X))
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
                                .p_4()
                                .gap_3()
                                .child(detail_kv("Request ID", &req.id, palette))
                                .child(detail_kv(
                                    "Model",
                                    req.actual_model
                                        .as_deref()
                                        .or(req.original_model.as_deref())
                                        .unwrap_or("unknown"),
                                    palette,
                                ))
                                .child(detail_kv(
                                    "Provider",
                                    if req.provider.trim().is_empty() {
                                        "direct"
                                    } else {
                                        req.provider.as_str()
                                    },
                                    palette,
                                ))
                                .child(detail_kv(
                                    "Strategy",
                                    &format!("{:?}", req.strategy),
                                    palette,
                                ))
                                .child(detail_kv(
                                    "Status",
                                    &format!("{:?}", req.status),
                                    palette,
                                ))
                                .child(detail_kv(
                                    "Latency",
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

fn render_provider_inspector(
    app_state: &Entity<AppState>,
    prov: GatewayProviderSummary,
    key_input: &Entity<InputState>,
    test_res: Option<qioqio_contract::api::ProviderTestResult>,
    confirm_remove: bool,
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
    let st_arm_rm = app_state.clone();
    let pid_confirm_rm = prov.id.clone();
    let st_confirm_rm = app_state.clone();
    let st_cancel_rm = app_state.clone();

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
                    Button::new("prov-insp-close")
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::X))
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
                                        .child("Enabled"),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "{} · {}",
                                            friendly_protocol(&prov.protocol),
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
                .child(detail_kv("Endpoint URL", &prov.base_url, palette))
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
                                .child("API Key (OS Keychain)"),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.5))
                                .text_color(palette.text_muted)
                                .child(if prov.key_stored {
                                    "Key stored in OS Keychain. Never echoed or saved to TOML."
                                } else if prov.is_local() {
                                    "Local endpoint — API key is optional."
                                } else {
                                    "No API key stored yet. Paste a key to store directly in OS Keychain."
                                }),
                        )
                        .child(Input::new(key_input).small())
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("prov-insp-save-key")
                                        .primary()
                                        .small()
                                        .label("Save to Keychain")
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
                                        Button::new("prov-insp-clear-key")
                                            .outline()
                                            .small()
                                            .label("Clear Key")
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
                                .child("Connectivity & Models"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("prov-insp-test")
                                        .outline()
                                        .small()
                                        .label("Test Connection")
                                        .on_click(move |_, _, cx| {
                                            let id = pid_test.clone();
                                            st_test.update(cx, |s, cx| {
                                                s.test_gateway_provider(id, false, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("prov-insp-discover")
                                        .ghost()
                                        .small()
                                        .label("Discover Models")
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
                                    "Reachable{}",
                                    res.latency_ms
                                        .map(|ms| format!(" · {:.0} ms", ms))
                                        .unwrap_or_default()
                                )
                            } else {
                                res.error.unwrap_or_else(|| "Connection check failed".into())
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
                                            .child(format!("Discovered models ({})", discovered.len())),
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
                // Danger zone: explicit 2-step removal (never exposed on list rows)
                .child(
                    h_flex()
                        .pt_3()
                        .gap_2()
                        .items_center()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(if confirm_remove {
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new("prov-insp-rm-confirm")
                                        .danger()
                                        .small()
                                        .label("Confirm Remove")
                                        .on_click(move |_, _, cx| {
                                            let id = pid_confirm_rm.clone();
                                            st_confirm_rm.update(cx, |s, cx| {
                                                s.store.provider_confirm_remove_id = None;
                                                s.store.selected_provider_id = None;
                                                s.delete_gateway_provider(id, cx);
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("prov-insp-rm-cancel")
                                        .ghost()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, _, cx| {
                                            st_cancel_rm.update(cx, |s, cx| {
                                                s.store.provider_confirm_remove_id = None;
                                                cx.notify();
                                            });
                                        }),
                                )
                                .into_any_element()
                        } else {
                            Button::new("prov-insp-rm-arm")
                                .ghost()
                                .small()
                                .label("Remove Provider…")
                                .on_click(move |_, _, cx| {
                                    let id = pid_arm_rm.clone();
                                    st_arm_rm.update(cx, |s, cx| {
                                        s.store.provider_confirm_remove_id = Some(id);
                                        cx.notify();
                                    });
                                })
                                .into_any_element()
                        }),
                ),
        )
}

/// Primary `Integrations` surface (External Agents / Skills & MCP / Browser Extension / Endpoints & Bypass).
pub fn render_integrations_view(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.integrations_tab;
    let agents = store.live_agents.clone();
    let acp_backends = store.local_acp_backends.clone();
    let active_backend = store.active_agent_backend;
    let caps = store.live_capabilities.clone();
    let pairs = store.live_extension_pairs.clone();
    let endpoints = store.live_endpoints.clone();
    let bypass = store.live_bypass.clone();
    let live_err = store.live_integrations_error.clone();

    let st_nav = app_state.clone();
    let st_refresh = app_state.clone();
    let st_scan = app_state.clone();

    let int_locale = store.active_locale();
    let subnav_items: Vec<(IntegrationsTab, &'static str)> = IntegrationsTab::ALL
        .into_iter()
        .map(|tab| (tab, tab.label_for(int_locale)))
        .collect();

    h_flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .items_stretch()
        .child(render_subnav_column(
            app_state,
            int_locale,
            PrimaryMode::Integrations,
            t(int_locale, UiText::ModeIntegrations),
            &subnav_items,
            active_tab,
            palette,
            move |tab, cx| {
                st_nav.update(cx, |s, cx| {
                    s.store.integrations_tab = tab;
                    if s.store.http_client.gateway_config().is_some() {
                        s.refresh_gateway_integrations(cx);
                    }
                    cx.notify();
                });
            },
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .px_8()
                .py_6()
                .overflow_y_scrollbar()
                .id("integrations-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(860.0))
                        .gap_5()
                        .children(live_err.map(|err| {
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.danger)
                                .child(err)
                        }))
                        .child(match active_tab {
                            IntegrationsTab::Agents => {
                                let st_rescan_acp = app_state.clone();
                                v_flex()
                                    .gap_6()
                                    .child(
                                        v_flex()
                                            .gap_4()
                                            .child(
                                                h_flex()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(flat_section_heading(
                                                        "ACP Coding Agents",
                                                        Some("Select the execution backend for workspace turns (Native Harness or local ACP adapters)."),
                                                        palette,
                                                    ))
                                                    .child(
                                                        Button::new("int-acp-rescan")
                                                            .outline()
                                                            .small()
                                                            .label("Re-scan PATH")
                                                            .on_click(move |_, _, cx| {
                                                                st_rescan_acp.update(cx, |s, cx| {
                                                                    s.refresh_local_acp_backends(cx);
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .children(acp_backends.into_iter().map(|item| {
                                                        let b = item.backend;
                                                        let is_active = b == active_backend;
                                                        let st_use = app_state.clone();
                                                        let (dot_color, status_text) = if item.installed {
                                                            (palette.success, "Installed")
                                                        } else if item.via_npx_fallback {
                                                            (palette.warning, "npx fallback")
                                                        } else {
                                                            (palette.text_muted, "Not installed")
                                                        };
                                                        let detail_line = item
                                                            .binary_path
                                                            .as_ref()
                                                            .map(|p| format!("{} · {}", b.command_summary(), p.display()))
                                                            .unwrap_or_else(|| format!("{} · {}", b.command_summary(), b.install_hint()));
                                                        h_flex()
                                                            .py_3()
                                                            .gap_3()
                                                            .justify_between()
                                                            .items_center()
                                                            .border_b_1()
                                                            .border_color(palette.border_subtle)
                                                            .child(
                                                                h_flex()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .items_center()
                                                                    .gap_3()
                                                                    .child(
                                                                        div()
                                                                            .w(px(28.0))
                                                                            .h(px(28.0))
                                                                            .flex_shrink_0()
                                                                            .rounded_lg()
                                                                            .bg(palette.bg_row_hover)
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .child(render_brand_icon(
                                                                                BrandIcon::for_agent_backend(b),
                                                                                palette.icon(16.0),
                                                                                palette,
                                                                            )),
                                                                    )
                                                                    .child(
                                                                        v_flex()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .gap_0p5()
                                                                            .child(
                                                                                h_flex()
                                                                                    .items_center()
                                                                                    .gap_2()
                                                                                    .child(
                                                                                        div()
                                                                                            .text_size(palette.fs(13.5))
                                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                                            .text_color(palette.text_primary)
                                                                                            .child(b.display_name()),
                                                                                    )
                                                                                    .child(
                                                                                        h_flex()
                                                                                            .items_center()
                                                                                            .gap_1()
                                                                                            .child(
                                                                                                div()
                                                                                                    .w(px(6.0))
                                                                                                    .h(px(6.0))
                                                                                                    .rounded_full()
                                                                                                    .bg(dot_color),
                                                                                            )
                                                                                            .child(
                                                                                                div()
                                                                                                    .text_size(palette.fs(11.5))
                                                                                                    .text_color(palette.text_muted)
                                                                                                    .child(status_text),
                                                                                            ),
                                                                                    ),
                                                                            )
                                                                            .child(
                                                                                div()
                                                                                    .text_size(palette.fs(11.5))
                                                                                    .text_color(palette.text_muted)
                                                                                    .truncate()
                                                                                    .child(detail_line),
                                                                            ),
                                                                    ),
                                                            )
                                                            .child(if is_active {
                                                                div()
                                                                    .px_2()
                                                                    .text_size(palette.fs(12.0))
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.accent)
                                                                    .child("Active")
                                                                    .into_any_element()
                                                            } else {
                                                                Button::new(ElementId::Name(
                                                                    format!("int-acp-use-{b:?}").into(),
                                                                ))
                                                                .ghost()
                                                                .small()
                                                                .label("Use")
                                                                .on_click(move |_, _, cx| {
                                                                    st_use.update(cx, |s, cx| {
                                                                        if s.store.request_agent_backend_switch(b) {
                                                                            s.probe_acp_models_for_backend(b, false, cx);
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                })
                                                                .into_any_element()
                                                            })
                                                    })),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_4()
                                            .child(
                                                h_flex()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(flat_section_heading(
                                                        "Observed Local Tools",
                                                        Some("Discovered local CLI, Desktop, and Web AI tools observed by qioqiod."),
                                                        palette,
                                                    ))
                                                    .child(
                                                        Button::new("int-agents-refresh")
                                                            .outline()
                                                            .small()
                                                            .label("Refresh")
                                                            .on_click(move |_, _, cx| {
                                                                st_refresh.update(cx, |s, cx| {
                                                                    s.refresh_gateway_integrations(cx);
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .when(agents.is_empty(), |col| {
                                                        col.child(
                                                            div()
                                                                .py_6()
                                                                .text_size(palette.fs(13.0))
                                                                .text_color(palette.text_muted)
                                                                .child("No external agents discovered by qioqiod yet."),
                                                        )
                                                    })
                                                    .children(agents.into_iter().map(|agent| {
                                                        let state_text = if agent.running {
                                                            "Running"
                                                        } else if agent.executable_exists.unwrap_or(false) {
                                                            "Installed"
                                                        } else {
                                                            "Config detected"
                                                        };
                                                        let model_note = agent
                                                            .current_model
                                                            .as_deref()
                                                            .map(|m| format!(" · {m}"))
                                                            .unwrap_or_default();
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
                                                                            .text_size(palette.fs(13.5))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(agent.name),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(format!(
                                                                                "{:?}{model_note} · {}",
                                                                                agent.kind, agent.path
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .child(
                                                                        div()
                                                                            .w(px(6.0))
                                                                            .h(px(6.0))
                                                                            .rounded_full()
                                                                            .bg(if agent.running {
                                                                                palette.success
                                                                            } else {
                                                                                palette.text_muted
                                                                            }),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_secondary)
                                                                            .child(state_text),
                                                                    ),
                                                            )
                                                    })),
                                            ),
                                    )
                                    .into_any_element()
                            }
                            IntegrationsTab::Capabilities => {
                                let local_skills = store.local_skills.clone();
                                let skills = caps.as_ref().map(|c| c.skills.clone()).unwrap_or_default();
                                let mcps = caps.as_ref().map(|c| c.mcp_servers.clone()).unwrap_or_default();
                                let st_rescan_local = app_state.clone();
                                v_flex()
                                    .gap_5()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(flat_section_heading(
                                                "Skills & MCP",
                                                Some("Local SKILL.md skills ($skill in Composer) and MCP servers governed by qioqiod."),
                                                palette,
                                            ))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("int-local-skills-rescan")
                                                            .outline()
                                                            .small()
                                                            .label("Re-scan Local")
                                                            .on_click(move |_, _, cx| {
                                                                st_rescan_local.update(cx, |s, cx| {
                                                                    s.store.refresh_local_skills();
                                                                    let n = s.store.local_skills.len();
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        format!("Found {n} local skill(s)"),
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("int-caps-scan")
                                                            .outline()
                                                            .small()
                                                            .label("Scan Gateway")
                                                            .on_click(move |_, _, cx| {
                                                                st_scan.update(cx, |s, cx| {
                                                                    s.scan_gateway_capabilities(cx);
                                                                });
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(format!(
                                                        "Local Workspace Skills ({})",
                                                        local_skills.len()
                                                    )),
                                            )
                                            .when(local_skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("No local SKILL.md files detected under workspace `skills/`, `.qioqio/skills/`, or `$QIOQIO_HOME/skills/`."),
                                                )
                                            })
                                            .children(local_skills.into_iter().take(20).map(|sk| {
                                                let sk_name = sk.name.clone();
                                                let sk_path = sk.path.display().to_string();
                                                let sk_path_display = sk_path.clone();
                                                let st_attach = app_state.clone();
                                                h_flex()
                                                    .py_2p5()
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
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(13.0))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(format!("${}", sk.name)),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fs(11.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(sk.source_label),
                                                                    ),
                                                            )
                                                            .when(!sk.description.is_empty(), |c| {
                                                                c.child(
                                                                    div()
                                                                        .text_size(palette.fs(12.0))
                                                                        .text_color(palette.text_secondary)
                                                                        .truncate()
                                                                        .child(sk.description),
                                                                )
                                                            })
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(11.0))
                                                                    .text_color(palette.text_muted)
                                                                    .truncate()
                                                                    .child(sk_path_display),
                                                            ),
                                                    )
                                                    .child(
                                                        Button::new(ElementId::Name(
                                                            format!("int-attach-sk-{}", sk.name).into(),
                                                        ))
                                                        .outline()
                                                        .small()
                                                        .label("Attach $skill")
                                                        .on_click(move |_, _, cx| {
                                                            let name = sk_name.clone();
                                                            let path = sk_path.clone();
                                                            st_attach.update(cx, |s, cx| {
                                                                s.store.add_composer_chip(
                                                                    ContextChipKind::Skill,
                                                                    &format!("${name}"),
                                                                    &path,
                                                                );
                                                                s.store.primary_mode = PrimaryMode::Workspace;
                                                                s.store.push_toast(
                                                                    ToastLevel::Success,
                                                                    format!("Attached ${name}"),
                                                                    Some(path),
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                            })),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(format!("Gateway Discovered Skills ({})", skills.len())),
                                            )
                                            .when(skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("No Gateway-indexed skills yet. Click Scan Gateway when qioqiod is running."),
                                                )
                                            })
                                            .children(skills.into_iter().take(20).map(|sk| {
                                                v_flex()
                                                    .py_2p5()
                                                    .gap_0p5()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(13.0))
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(sk.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(sk.source_label),
                                                            ),
                                                    )
                                                    .when(!sk.description.is_empty(), |c| {
                                                        c.child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_secondary)
                                                                .child(sk.description),
                                                        )
                                                    })
                                            })),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(format!("MCP Servers ({})", mcps.len())),
                                            )
                                            .when(mcps.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("No MCP servers detected."),
                                                )
                                            })
                                            .children(mcps.into_iter().map(|srv| {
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
                                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(srv.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fs(12.0))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!(
                                                                        "{} · {}",
                                                                        srv.transport, srv.command_or_url
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_secondary)
                                                            .child(srv.connection_status),
                                                    )
                                            })),
                                    )
                                    .into_any_element()
                            }
                            IntegrationsTab::Browser => {
                                let gw_endpoint_label = store
                                    .http_client
                                    .gateway_config()
                                    .map(|ep| format!("Connected to {} · Ready for pairing", ep.base_url));
                                let st_ext_start = app_state.clone();
                                v_flex()
                                .gap_4()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(flat_section_heading(
                                            "Browser Extension",
                                            Some("MV3 web AI bridge with explicit user pairing and opt-in workspace disclosure."),
                                            palette,
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .when(gw_endpoint_label.is_none(), |row| {
                                                    row.child(
                                                        Button::new("int-ext-start-gw")
                                                            .primary()
                                                            .small()
                                                            .label("Start qioqiod")
                                                            .on_click(move |_, _, cx| {
                                                                st_ext_start.update(cx, |s, cx| {
                                                                    s.start_or_connect_qioqiod(cx);
                                                                });
                                                            }),
                                                    )
                                                })
                                                .child(
                                                    Button::new("int-ext-refresh")
                                                        .outline()
                                                        .small()
                                                        .label("Refresh")
                                                        .on_click(move |_, _, cx| {
                                                            st_refresh.update(cx, |s, cx| {
                                                                s.refresh_gateway_integrations(cx);
                                                            });
                                                        }),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(12.0))
                                        .text_color(if gw_endpoint_label.is_some() {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(gw_endpoint_label.unwrap_or_else(|| {
                                            "qioqiod is not connected. Start qioqiod before pairing the Chrome extension.".to_owned()
                                        })),
                                )
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .when(pairs.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .py_6()
                                                    .text_size(palette.fs(13.0))
                                                    .text_color(palette.text_muted)
                                                    .child("No pending browser extension pairing requests. Start pairing from the QioQio Chrome extension to approve here."),
                                            )
                                        })
                                        .children(pairs.into_iter().map(|sess| {
                                            let pid_ok = sess.pair_id.clone();
                                            let pid_no = sess.pair_id.clone();
                                            let st_ok = app_state.clone();
                                            let st_no = app_state.clone();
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
                                                                .text_size(palette.fs(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(
                                                                    sess.extension_name
                                                                        .unwrap_or_else(|| sess.extension_id.clone()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(sess.extension_origin),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(
                                                            Button::new(ElementId::Name(
                                                                format!("ext-ok-{}", sess.pair_id).into(),
                                                            ))
                                                            .primary()
                                                            .small()
                                                            .label("Approve")
                                                            .on_click(move |_, _, cx| {
                                                                let id = pid_ok.clone();
                                                                st_ok.update(cx, |s, cx| {
                                                                    s.decide_extension_pair(id, true, cx);
                                                                });
                                                            }),
                                                        )
                                                        .child(
                                                            Button::new(ElementId::Name(
                                                                format!("ext-no-{}", sess.pair_id).into(),
                                                            ))
                                                            .danger()
                                                            .small()
                                                            .label("Reject")
                                                            .on_click(move |_, _, cx| {
                                                                let id = pid_no.clone();
                                                                st_no.update(cx, |s, cx| {
                                                                    s.decide_extension_pair(id, false, cx);
                                                                });
                                                            }),
                                                        ),
                                                )
                                        })),
                                )
                                .into_any_element()
                            }
                            IntegrationsTab::Endpoints => v_flex()
                                .gap_5()
                                .child(flat_section_heading(
                                    "Endpoints & Bypass",
                                    Some("Registered LLM endpoint allowlist and passthrough bypass domains."),
                                    palette,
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
                                                .child(format!(
                                                    "LLM Endpoints ({})",
                                                    endpoints.len()
                                                )),
                                        )
                                        .when(endpoints.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .py_3()
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child("No endpoints loaded from qioqiod."),
                                            )
                                        })
                                        .children(endpoints.into_iter().take(20).map(|ep| {
                                            let eid = ep.id.clone();
                                            let eid_ctx = ep.id.clone();
                                            let hosts_str = ep.hosts.join(", ");
                                            let hosts_copy = hosts_str.clone();
                                            let enabled = ep.enabled;
                                            let st_ep = app_state.clone();
                                            let st_ep_ctx = app_state.clone();
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("int-ep-row-{}", ep.id).into(),
                                                ))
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
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(ep.id.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "{} · {}",
                                                                    ep.adapter, hosts_str
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    Switch::new(ElementId::Name(
                                                        format!("int-ep-sw-{}", ep.id).into(),
                                                    ))
                                                    .checked(enabled)
                                                    .on_change(move |v, _, cx| {
                                                        let id = eid.clone();
                                                        let next = *v;
                                                        st_ep.update(cx, |s, cx| {
                                                            s.toggle_gateway_endpoint(id, next, cx);
                                                        });
                                                    }),
                                                )
                                                .context_menu(move |menu, _, _| {
                                                    let st_t = st_ep_ctx.clone();
                                                    let st_c = st_ep_ctx.clone();
                                                    let st_d = st_ep_ctx.clone();
                                                    let id_t = eid_ctx.clone();
                                                    let id_d = eid_ctx.clone();
                                                    let hc = hosts_copy.clone();
                                                    menu.item(
                                                        PopupMenuItem::new(if enabled {
                                                            "Disable endpoint"
                                                        } else {
                                                            "Enable endpoint"
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let id = id_t.clone();
                                                            st_t.update(cx, |s, cx| {
                                                                s.toggle_gateway_endpoint(
                                                                    id, !enabled, cx,
                                                                );
                                                            });
                                                        }),
                                                    )
                                                    .item(
                                                        PopupMenuItem::new("Copy hosts")
                                                            .icon(Icon::new(LucideIcon::Copy))
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        hc.clone(),
                                                                    ),
                                                                );
                                                                st_c.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        "Copied endpoint hosts",
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .separator()
                                                    .item(
                                                        PopupMenuItem::new("Delete custom endpoint")
                                                            .icon(Icon::new(LucideIcon::Trash))
                                                            .on_click(move |_, _, cx| {
                                                                let id = id_d.clone();
                                                                st_d.update(cx, |s, cx| {
                                                                    s.delete_gateway_endpoint(
                                                                        id, cx,
                                                                    );
                                                                });
                                                            }),
                                                    )
                                                })
                                        })),
                                )
                                .when_some(bypass, |col, snap| {
                                    let custom_rules: Vec<qioqio_contract::api::BypassRule> = snap
                                        .endpoints
                                        .into_iter()
                                        .chain(snap.apps)
                                        .collect();
                                    col.child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .pb_1()
                                                    .text_size(palette.fs(13.0))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(format!(
                                                        "Global Bypass Hosts ({})",
                                                        snap.global.len()
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .py_2p5()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_secondary)
                                                    .child(if snap.global.is_empty() {
                                                        "No global bypass hosts configured.".to_owned()
                                                    } else {
                                                        snap.global.join(" · ")
                                                    }),
                                            )
                                            .when(!custom_rules.is_empty(), |box_el| {
                                                box_el.children(custom_rules.into_iter().map(|br| {
                                                    let bid = br.id.clone();
                                                    let st_b = app_state.clone();
                                                    let label = br
                                                        .host
                                                        .clone()
                                                        .or_else(|| br.app_stable_key.clone())
                                                        .unwrap_or_else(|| br.id.clone());
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("int-bypass-{}", br.id).into(),
                                                        ))
                                                        .py_2()
                                                        .justify_between()
                                                        .items_center()
                                                        .border_t_1()
                                                        .border_color(palette.border_subtle)
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.5))
                                                                .text_color(palette.text_primary)
                                                                .child(format!(
                                                                    "{label} · {}",
                                                                    br.id
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(11.5))
                                                                .text_color(palette.text_muted)
                                                                .child(if br.enabled {
                                                                    "Active"
                                                                } else {
                                                                    "Disabled"
                                                                }),
                                                        )
                                                        .context_menu(move |menu, _, _| {
                                                            let st_rm = st_b.clone();
                                                            let id_rm = bid.clone();
                                                            menu.item(
                                                                PopupMenuItem::new(
                                                                    "Remove bypass rule",
                                                                )
                                                                .icon(Icon::new(LucideIcon::Trash))
                                                                .on_click(move |_, _, cx| {
                                                                    let id = id_rm.clone();
                                                                    st_rm.update(cx, |s, cx| {
                                                                        s.delete_gateway_bypass_rule(
                                                                            id, cx,
                                                                        );
                                                                    });
                                                                }),
                                                            )
                                                        })
                                                }))
                                            }),
                                    )
                                })
                                .into_any_element(),
                        }),
                ),
        )
}

/// Primary `Settings` surface (pinned at bottom of Left Rail).
/// General & Appearance auto-save immediately; side-effectful Network & Diagnostics stay explicit.
pub fn render_settings_view(
    app_state: &Entity<AppState>,
    inputs: WorkspaceViewInputs<'_>,
    palette: &T3Palette,
    system_is_dark: bool,
    cx: &App,
) -> impl IntoElement {
    let remote_url_in = inputs.remote_ws_url.clone();
    let remote_tok_in = inputs.remote_ws_token.clone();
    let store = &app_state.read(cx).store;
    let active_tab = match store.settings_tab {
        SettingsTab::Appearance => SettingsTab::General,
        other => other,
    };
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let gw_history = store.live_gateway_approval_history.clone();
    let harness_history = store.resolved_harness_approvals();
    let diag_checks = store.live_diagnostics_checks.clone();
    let diag_running = store.live_diagnostics_running;
    let diag_err = store.live_diagnostics_error.clone();
    let config_path_str = store.config_path.display().to_string();
    let db_label = store.db.path_label();

    let st_nav = app_state.clone();
    let st_sys = app_state.clone();
    let st_cream = app_state.clone();
    let st_mid = app_state.clone();
    let st_density = app_state.clone();
    let st_cp = app_state.clone();
    let st_dev_tools = app_state.clone();
    let st_refresh = app_state.clone();
    let st_restore = app_state.clone();
    let st_retake = app_state.clone();
    let st_offline_rec = app_state.clone();
    let st_restart_svc = app_state.clone();
    let st_diag = app_state.clone();

    let locale = store.active_locale();
    let subnav_items: Vec<(SettingsTab, &'static str)> = SettingsTab::ALL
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
        .child(render_subnav_column(
            app_state,
            locale,
            PrimaryMode::Settings,
            t(locale, UiText::ModeSettings),
            &subnav_items,
            active_tab,
            palette,
            move |tab, cx| {
                st_nav.update(cx, |s, cx| {
                    s.store.settings_tab = tab;
                    if tab == SettingsTab::Environment {
                        s.refresh_env_self_check(cx);
                    }
                    if matches!(tab, SettingsTab::Gateway | SettingsTab::Models | SettingsTab::StorageToml)
                        && s.store.http_client.gateway_config().is_some()
                    {
                        s.refresh_gateway_control(cx);
                    }
                    cx.notify();
                });
            },
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .px_8()
                .py_6()
                .overflow_y_scrollbar()
                .id("settings-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(780.0))
                        .gap_6()
                        .child(match active_tab {
                            SettingsTab::General | SettingsTab::Appearance => v_flex()
                                .gap_6()
                                .child(flat_section_heading(
                                    t(locale, UiText::SettingsGeneralTitle),
                                    Some(t(locale, UiText::SettingsGeneralSub)),
                                    palette,
                                ))
                                // Theme picker: System / QioQio Cream / QioQio Midnight
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_stretch()
                                        .gap_3()
                                        .child(theme_option(
                                            t(locale, UiText::SettingsThemeSystem),
                                            t(locale, UiText::SettingsThemeSystemDesc),
                                            if system_is_dark {
                                                rgb(0x15181D).into()
                                            } else {
                                                rgb(0xFAF7F2).into()
                                            },
                                            palette.accent,
                                            cfg.theme_mode == ThemePreference::System,
                                            palette,
                                            move |cx| {
                                                st_sys.update(cx, |s, cx| {
                                                    s.store.set_theme_mode(ThemePreference::System);
                                                    cx.notify();
                                                });
                                                apply_t3_theme_resolved(system_is_dark, cx);
                                            },
                                        ))
                                        .child(theme_option(
                                            t(locale, UiText::SettingsThemeCream),
                                            t(locale, UiText::SettingsThemeCreamDesc),
                                            rgb(0xFAF7F2).into(),
                                            rgb(0x326DA0).into(),
                                            cfg.theme_mode == ThemePreference::Light,
                                            palette,
                                            move |cx| {
                                                st_cream.update(cx, |s, cx| {
                                                    s.store.set_theme_mode(ThemePreference::Light);
                                                    cx.notify();
                                                });
                                                apply_t3_theme_resolved(false, cx);
                                            },
                                        ))
                                        .child(theme_option(
                                            t(locale, UiText::SettingsThemeMidnight),
                                            t(locale, UiText::SettingsThemeMidnightDesc),
                                            rgb(0x15181D).into(),
                                            rgb(0x78B4E5).into(),
                                            cfg.theme_mode == ThemePreference::Dark,
                                            palette,
                                            move |cx| {
                                                st_mid.update(cx, |s, cx| {
                                                    s.store.set_theme_mode(ThemePreference::Dark);
                                                    cx.notify();
                                                });
                                                apply_t3_theme_resolved(true, cx);
                                            },
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        // Language switcher row (System / English / 简体中文 — extensible)
                                        .child({
                                            let current_lang = cfg.language;
                                            let sys_resolved = LanguagePreference::System.resolve();
                                            h_flex()
                                                .id("set-language-row")
                                                .w_full()
                                                .min_w_0()
                                                .py_3p5()
                                                .gap_4()
                                                .justify_between()
                                                .items_center()
                                                .border_b_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(t(locale, UiText::SettingsLanguageLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(t(locale, UiText::SettingsLanguageDesc)),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_wrap()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .flex_shrink_0()
                                                        .children(LanguagePreference::ALL.iter().map(|&pref| {
                                                            let active = current_lang == pref;
                                                            let st_l = app_state.clone();
                                                            let lbl = match pref {
                                                                LanguagePreference::System => format!(
                                                                    "{} ({})",
                                                                    t(locale, UiText::SettingsLanguageSystem),
                                                                    sys_resolved.native_name()
                                                                ),
                                                                LanguagePreference::EnUs => "English".to_owned(),
                                                                LanguagePreference::ZhCn => "简体中文".to_owned(),
                                                            };
                                                            Button::new(ElementId::Name(
                                                                format!("set-lang-{}", pref.id_slug()).into(),
                                                            ))
                                                            .small()
                                                            .outline()
                                                            .when(active, |b| b.bg(palette.bg_row_active))
                                                            .label(lbl)
                                                            .on_click(move |_, _, cx| {
                                                                st_l.update(cx, |s, cx| {
                                                                    s.store.set_language(pref);
                                                                    cx.notify();
                                                                });
                                                            })
                                                        })),
                                                )
                                                .test_support()
                                        })
                                        .child({
                                            let current_font = cfg.clamped_ui_font_size();
                                            let presets =
                                                crate::infra::config::UI_FONT_SIZE_PRESETS;
                                            let st_dec = app_state.clone();
                                            let st_inc = app_state.clone();
                                            h_flex()
                                                .py_3p5()
                                                .gap_4()
                                                .justify_between()
                                                .items_center()
                                                .border_b_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(t(locale, UiText::SettingsFontSizeLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(t(locale, UiText::SettingsFontSizeDesc)),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_wrap()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .flex_shrink_0()
                                                        .children(presets.iter().map(|&(lbl, sz)| {
                                                            let active = (current_font - sz).abs() < 0.25;
                                                            let st_p = app_state.clone();
                                                            Button::new(ElementId::Name(
                                                                format!("set-font-preset-{lbl}").into(),
                                                            ))
                                                            .small()
                                                            .outline()
                                                            .when(active, |b| b.bg(palette.bg_row_active))
                                                            .label(lbl)
                                                            .on_click(move |_, _, cx| {
                                                                st_p.update(cx, |s, cx| {
                                                                    s.store.set_ui_font_size(sz);
                                                                    cx.notify();
                                                                });
                                                            })
                                                        }))
                                                        .child(
                                                            Button::new("set-font-dec")
                                                                .ghost()
                                                                .small()
                                                                .label("−")
                                                                .on_click(move |_, _, cx| {
                                                                    st_dec.update(cx, |s, cx| {
                                                                        let next = s.store.config.clamped_ui_font_size() - 0.5;
                                                                        s.store.set_ui_font_size(next);
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w(px(44.0))
                                                                .text_center()
                                                                .text_size(palette.fs(12.5))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(format!("{current_font:.1}px")),
                                                        )
                                                        .child(
                                                            Button::new("set-font-inc")
                                                                .ghost()
                                                                .small()
                                                                .label("+")
                                                                .on_click(move |_, _, cx| {
                                                                    st_inc.update(cx, |s, cx| {
                                                                        let next = s.store.config.clamped_ui_font_size() + 0.5;
                                                                        s.store.set_ui_font_size(next);
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                        ),
                                                )
                                        })
                                        .child(setting_toggle_row(
                                            "Compact thread rows",
                                            "Show denser vertical spacing in the Workspace sidebar.",
                                            "set-view-compact",
                                            cfg.density == UiDensity::Compact,
                                            palette,
                                            move |_, cx| {
                                                st_density.update(cx, |s, cx| {
                                                    s.store.toggle_density();
                                                    cx.notify();
                                                });
                                            },
                                        ))
                                        .child(setting_toggle_row(
                                            "Auto-checkpoint before turns",
                                            "Record a durable Git checkpoint before the agent edits files.",
                                            "set-view-autocheckpoint",
                                            cfg.auto_checkpoint,
                                            palette,
                                            move |v, cx| {
                                                st_cp.update(cx, |s, cx| {
                                                    s.store.set_auto_checkpoint(v);
                                                    cx.notify();
                                                });
                                            },
                                        ))
                                        .child(setting_toggle_row(
                                            t(locale, UiText::SettingsCloseBehaviorLabel),
                                            t(locale, UiText::SettingsCloseBehaviorDesc),
                                            "set-view-close-behavior",
                                            cfg.close_behavior == WindowCloseBehavior::HideToBackground,
                                            palette,
                                            {
                                                let st_close = app_state.clone();
                                                move |v, cx| {
                                                    st_close.update(cx, |s, cx| {
                                                        s.store.set_close_behavior(if v {
                                                            WindowCloseBehavior::HideToBackground
                                                        } else {
                                                            WindowCloseBehavior::Quit
                                                        });
                                                        cx.notify();
                                                    });
                                                }
                                            },
                                        ))
                                        .child(setting_toggle_row(
                                            t(locale, UiText::SettingsAutoStartLabel),
                                            t(locale, UiText::SettingsAutoStartDesc),
                                            "set-view-auto-daemon",
                                            cfg.auto_start_daemon,
                                            palette,
                                            {
                                                let st_auto = app_state.clone();
                                                move |v, cx| {
                                                    st_auto.update(cx, |s, cx| {
                                                        s.store.set_auto_start_daemon(v);
                                                        cx.notify();
                                                    });
                                                }
                                            },
                                        )),
                                )
                                .into_any_element(),
                            SettingsTab::Environment => {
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
                                    .unwrap_or_else(|| "pending".to_owned());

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
                                    "Running live environment self-check…".to_owned()
                                } else if blocking > 0 {
                                    format!(
                                        "{blocking} blocking issue(s) must be fixed before live chat turns can succeed (checked {checked_at})."
                                    )
                                } else if warnings > 0 {
                                    format!(
                                        "0 blocking issues · {warnings} item(s) need attention · {ready} ready (checked {checked_at})."
                                    )
                                } else {
                                    format!(
                                        "Environment ready for live chat & coding · {ready} ready, {optional_missing} optional missing (checked {checked_at})."
                                    )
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
                                                        "Environment & Self-Check",
                                                        Some("Honest live audit of runtime binaries, API keys / ACP agents, and CLI tools — with one-click repair."),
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
                                                            Button::new("env-chk-autofix")
                                                                .primary()
                                                                .small()
                                                                .label("Auto-Fix Safe Items")
                                                                .on_click(move |_, _, cx| {
                                                                    st_autofix.update(cx, |s, cx| {
                                                                        s.run_safe_env_auto_fixes(cx);
                                                                    });
                                                                }),
                                                        )
                                                    })
                                                    .child(
                                                        Button::new("env-chk-recheck")
                                                            .outline()
                                                            .small()
                                                            .label(if running {
                                                                "Checking…"
                                                            } else {
                                                                "Re-check All"
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                st_recheck.update(cx, |s, cx| {
                                                                    s.refresh_env_self_check(cx);
                                                                });
                                                            }),
                                                    ),
                                            ),
                                    )
                                    // Honest top summary banner + counts
                                    .child(
                                        v_flex()
                                            .p_3p5()
                                            .gap_2()
                                            .rounded_xl()
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(if blocking > 0 {
                                                palette.danger
                                            } else if warnings > 0 {
                                                palette.warning
                                            } else {
                                                palette.border
                                            })
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .w(px(8.0))
                                                            .h(px(8.0))
                                                            .rounded_full()
                                                            .bg(banner_color),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.sm)
                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary)
                                                            .child(banner_text),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_6()
                                                    .pt_1()
                                                    .child(metric_col("Blocking", &blocking.to_string(), palette))
                                                    .child(metric_col("Attention", &warnings.to_string(), palette))
                                                    .child(metric_col("Ready", &ready.to_string(), palette))
                                                    .child(metric_col(
                                                        "Optional missing",
                                                        &optional_missing.to_string(),
                                                        palette,
                                                    )),
                                            ),
                                    )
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
                                                        .child(cat.label()),
                                                )
                                                .children(cat_items.into_iter().map(|item| {
                                                    let (dot_color, badge_bg, badge_fg) =
                                                        match item.severity {
                                                            EnvCheckSeverity::Ready => (
                                                                palette.success,
                                                                palette.success_soft,
                                                                palette.success,
                                                            ),
                                                            EnvCheckSeverity::Blocking => (
                                                                palette.danger,
                                                                palette.danger_soft,
                                                                palette.danger,
                                                            ),
                                                            EnvCheckSeverity::Warning => (
                                                                palette.warning,
                                                                palette.warning_soft,
                                                                palette.warning,
                                                            ),
                                                            EnvCheckSeverity::OptionalMissing => (
                                                                palette.text_muted,
                                                                palette.bg_surface,
                                                                palette.text_muted,
                                                            ),
                                                        };
                                                    let is_busy = busy_id.as_deref()
                                                        == Some(item.id.as_str());
                                                    let item_id = item.id.clone();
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
                                                                        .gap_2()
                                                                        .when(cat == EnvCheckCategory::AcpAgents, |row| {
                                                                            row.child(render_brand_icon(
                                                                                BrandIcon::for_provider_or_model(&item.title),
                                                                                palette.icon(15.0),
                                                                                palette,
                                                                            ))
                                                                        })
                                                                        .child(
                                                                            div()
                                                                                .w(px(7.0))
                                                                                .h(px(7.0))
                                                                                .rounded_full()
                                                                                .flex_shrink_0()
                                                                                .bg(dot_color),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_size(palette.fonts.sm)
                                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                                .text_color(palette.text_primary)
                                                                                .child(item.title),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .px_1p5()
                                                                                .py(px(1.0))
                                                                                .rounded_sm()
                                                                                .bg(badge_bg)
                                                                                .text_size(palette.fonts.micro)
                                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                                .text_color(badge_fg)
                                                                                .child(item.severity.label()),
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .pl_3p5()
                                                                        .text_size(palette.fonts.xs)
                                                                        .text_color(palette.text_muted)
                                                                        .child(item.detail),
                                                                ),
                                                        )
                                                        .when_some(item.fix_action, |row, act| {
                                                            let lbl = if is_busy {
                                                                "Working…".to_owned()
                                                            } else {
                                                                act.button_label()
                                                            };
                                                            let btn_id = ElementId::Name(
                                                                format!("env-fix-{}", item_id).into(),
                                                            );
                                                            let btn = match sev {
                                                                EnvCheckSeverity::Blocking => {
                                                                    Button::new(btn_id).primary().small()
                                                                }
                                                                EnvCheckSeverity::Ready => {
                                                                    Button::new(btn_id).ghost().small()
                                                                }
                                                                _ => Button::new(btn_id).outline().small(),
                                                            };
                                                            row.child(
                                                                btn.disabled(is_busy)
                                                                    .label(lbl)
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
                            SettingsTab::Gateway => v_flex()
                                .gap_5()
                                .child(flat_section_heading(
                                    "Security & Approvals",
                                    Some("M10 safety policies are enforced by the runtime and cannot be bypassed by UI actions."),
                                    palette,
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
                                                .child(format!(
                                                    "Approval History ({})",
                                                    harness_history.len() + gw_history.len()
                                                )),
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
                                                        .child("No completed approval decisions recorded in this session."),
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
                                                            .child(dec.label()),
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
                                                                .child(format!(
                                                                    "Gateway · {}",
                                                                    appr.capability_name
                                                                )),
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
                                .into_any_element(),
                            SettingsTab::Models => {
                                let proxy_summary = match &live_status {
                                    Some(st) => match st.system_proxy.state {
                                        qioqio_contract::api::HealthState::Ok => {
                                            "System proxy takeover is active."
                                        }
                                        qioqio_contract::api::HealthState::Disabled => {
                                            "Optional system proxy takeover is not enabled (normal for direct workspace use)."
                                        }
                                        _ => "System proxy requires attention. Use Restore System Proxy to revert cleanly.",
                                    },
                                    None => "qioqiod is not connected. Start the local background service to manage network routing.",
                                };
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        "Network & Service",
                                        Some("Actions here affect OS-level proxy settings and require explicit confirmation."),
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
                                                            .child("System Proxy Takeover"),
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
                                                        Button::new("set-net-refresh")
                                                            .outline()
                                                            .small()
                                                            .label("Refresh Status")
                                                            .on_click(move |_, _, cx| {
                                                                st_refresh.update(cx, |s, cx| {
                                                                    s.refresh_gateway_control(cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("set-net-restore")
                                                            .outline()
                                                            .small()
                                                            .label("Restore System Proxy")
                                                            .on_click(move |_, _, cx| {
                                                                st_restore.update(cx, |s, cx| {
                                                                    s.run_gateway_proxy_action(true, cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("set-net-retake")
                                                            .ghost()
                                                            .small()
                                                            .label("Re-apply Proxy")
                                                            .on_click(move |_, _, cx| {
                                                                st_retake.update(cx, |s, cx| {
                                                                    s.run_gateway_proxy_action(false, cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("set-net-offline-recovery")
                                                            .ghost()
                                                            .small()
                                                            .label("Offline Emergency Restore")
                                                            .on_click(move |_, _, cx| {
                                                                st_offline_rec.update(cx, |s, cx| {
                                                                    s.emergency_restore_proxy_offline(cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("set-net-start-qioqiod")
                                                            .ghost()
                                                            .small()
                                                            .label("Start / Connect qioqiod")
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
                                                        Button::new("set-net-restart-svc")
                                                            .ghost()
                                                            .small()
                                                            .label("Restart Service")
                                                            .on_click(move |_, _, cx| {
                                                                st_restart_svc.update(cx, |s, cx| {
                                                                    s.restart_local_daemon(cx);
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
                                        let st_ca_copy = app_state.clone();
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
                                                            .child("Local Gateway Root CA"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(if ca_status.initialized {
                                                                palette.success
                                                            } else {
                                                                palette.text_muted
                                                            })
                                                            .child(if ca_status.initialized {
                                                                format!("Initialized · {ca_path_str}")
                                                            } else {
                                                                format!("Not initialized · Expected at {ca_path_str}")
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("set-net-ca-init")
                                                            .outline()
                                                            .small()
                                                            .label(if ca_status.initialized {
                                                                "Verify / Re-check CA"
                                                            } else {
                                                                "Initialize Local CA"
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                st_ca_init.update(cx, |s, cx| {
                                                                    s.init_local_ca(cx);
                                                                });
                                                            }),
                                                    )
                                                    .child(
                                                        Button::new("set-net-ca-copy")
                                                            .ghost()
                                                            .small()
                                                            .label("Copy CA Path")
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        ca_path_copy.clone(),
                                                                    ),
                                                                );
                                                                st_ca_copy.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        "CA path copied",
                                                                        Some(ca_path_copy.clone()),
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    ),
                                            )
                                    })
                                    .child({
                                        let url_in_conn = remote_url_in.clone();
                                        let tok_in_conn = remote_tok_in.clone();
                                        let url_in_save = remote_url_in.clone();
                                        let st_ws_conn = app_state.clone();
                                        let st_ws_save = app_state.clone();
                                        let saved_remotes = cfg.remote_daemons.clone();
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
                                                            .child("Remote Daemon Pairing (WebSocket / SSH Tunnel)"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_muted)
                                                            .child("Attach to a remote `qioqio-harness daemon --ws` endpoint. Saved targets store URLs only; session tokens stay in memory."),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(220.0))
                                                            .child(Input::new(&remote_url_in).small()),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(270.0))
                                                            .child(Input::new(&remote_tok_in).small()),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("set-net-ws-connect")
                                                            .primary()
                                                            .small()
                                                            .label("Connect")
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
                                                        Button::new("set-net-ws-save")
                                                            .outline()
                                                            .small()
                                                            .label("Save Target")
                                                            .on_click(move |_, _, cx| {
                                                                let ws_url = url_in_save.read(cx).value().to_string();
                                                                let host_label = ws_url
                                                                    .trim()
                                                                    .trim_start_matches("wss://")
                                                                    .trim_start_matches("ws://")
                                                                    .split('/')
                                                                    .next()
                                                                    .unwrap_or("remote-daemon")
                                                                    .to_owned();
                                                                st_ws_save.update(cx, |s, cx| {
                                                                    if s.store.add_remote_daemon_profile(host_label, ws_url) {
                                                                        s.store.push_toast(
                                                                            ToastLevel::Success,
                                                                            "Saved remote daemon target",
                                                                            Some("URL saved without plaintext token".into()),
                                                                        );
                                                                    }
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
                                                                            div()
                                                                                .text_size(palette.fs(12.5))
                                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                                .text_color(palette.text_primary)
                                                                                .truncate()
                                                                                .child(prof.name),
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
                                                                            Button::new(ElementId::Name(
                                                                                format!("set-net-ws-saved-conn-{idx}").into(),
                                                                            ))
                                                                            .outline()
                                                                            .xsmall()
                                                                            .label("Connect")
                                                                            .on_click(move |_, window, cx| {
                                                                                let url = ws_for_conn.clone();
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
                                                                                    s.attach_remote_ws_session(url, tok, cx);
                                                                                });
                                                                            }),
                                                                        )
                                                                        .child(
                                                                            Button::new(ElementId::Name(
                                                                                format!("set-net-ws-saved-rm-{idx}").into(),
                                                                            ))
                                                                            .ghost()
                                                                            .xsmall()
                                                                            .label("Remove")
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
                                    .into_any_element()
                            }
                            SettingsTab::GitWorktrees => {
                                let st_adaptive = app_state.clone();
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        "Workspace & Git",
                                        Some("Defaults used when creating new threads, isolated Git worktrees, and M6 adaptive Harness routing."),
                                        palette,
                                    ))
                                    .child(
                                        v_flex()
                                            .border_t_1()
                                            .border_color(palette.border_subtle)
                                            .child(flat_info_row("Default model", &cfg.default_model_id, palette))
                                            .child(flat_info_row(
                                                "Default reasoning effort",
                                                cfg.default_reasoning_effort.label(),
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                "Default work mode",
                                                cfg.default_work_mode.label(),
                                                palette,
                                            ))
                                            .child(flat_info_row("Worktree branch prefix", &cfg.worktree_prefix, palette))
                                            .child(setting_toggle_row(
                                                "Adaptive Harness routing (M6)",
                                                "Defers heavy hook plugins on lightweight read-only prompts while keeping security guards and KV-cache prefixes intact.",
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
                                    .into_any_element()
                            }
                            SettingsTab::StorageToml => v_flex()
                                .gap_6()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(flat_section_heading(
                                            "Diagnostics & Advanced",
                                            Some("Live self-checks, internal service endpoints, local storage paths, and developer tools."),
                                            palette,
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .child({
                                                    let st_doc = app_state.clone();
                                                    Button::new("set-diag-doctor")
                                                        .outline()
                                                        .small()
                                                        .label("Run Harness Doctor")
                                                        .on_click(move |_, _, cx| {
                                                            st_doc.update(cx, |s, cx| {
                                                                s.run_harness_doctor(cx);
                                                            });
                                                        })
                                                })
                                                .child(
                                                    Button::new("set-diag-run")
                                                        .outline()
                                                        .small()
                                                        .label(if diag_running {
                                                            "Running…"
                                                        } else {
                                                            "Run Gateway Checks"
                                                        })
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
                                                "Auth Authority",
                                                &format!(
                                                    "{} ({} gateway providers)",
                                                    doc.auth_authority, doc.registered_providers
                                                ),
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                "qioqiod Daemon",
                                                &format!(
                                                    "{} · {} hosted sessions",
                                                    doc.daemon_status, doc.hosted_session_count
                                                ),
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                "ACP Adapters",
                                                &format!(
                                                    "{}/{} on PATH ({})",
                                                    doc.acp_ready_count,
                                                    doc.acp_total_count,
                                                    doc.acp_summary
                                                ),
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
                                                        .child(format!(
                                                            "Active Thread Event Tree ({} events)",
                                                            events.len()
                                                        )),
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
                                                            Button::new(ElementId::Name(
                                                                format!("ev-rewind-{}", ev.event_id).into(),
                                                            ))
                                                            .ghost()
                                                            .xsmall()
                                                            .label("Rewind here")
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
                                                            .child(if chk.ok { "OK" } else { "Check" }),
                                                    )
                                            })),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .child(flat_info_row(
                                            "Service internals",
                                            &match &live_status {
                                                Some(st) => format!(
                                                    "Phase: {:?} · Gateway :{} · Frontend :{} · Proxy: {:?}",
                                                    st.phase,
                                                    st.gateway.port,
                                                    st.frontend.port,
                                                    st.system_proxy.state
                                                ),
                                                None => "Disconnected".to_owned(),
                                            },
                                            palette,
                                        ))
                                        .child(flat_info_row("Preferences TOML", &config_path_str, palette))
                                        .child(flat_info_row("Local SQLite WAL", db_label, palette))
                                        .child(setting_toggle_row(
                                            "Show Developer Panel controls",
                                            "Expose mock transport and preset inspector buttons in Workspace chrome (Ctrl+Shift+D).",
                                            "set-view-devtools",
                                            cfg.show_developer_tools,
                                            palette,
                                            move |v, cx| {
                                                st_dev_tools.update(cx, |s, cx| {
                                                    s.store.set_show_developer_tools(v);
                                                    cx.notify();
                                                });
                                            },
                                        )),
                                )
                                .into_any_element(),
                        }),
                ),
        )
}

fn detail_kv(label: &str, value: &str, palette: &T3Palette) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(palette.fs(11.5))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fs(12.5))
                .text_color(palette.text_primary)
                .child(value.to_owned()),
        )
}

fn flat_info_row(label: &str, value: &str, palette: &T3Palette) -> impl IntoElement {
    h_flex()
        .py_3()
        .justify_between()
        .items_center()
        .gap_4()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .text_size(palette.fs(13.0))
                .text_color(palette.text_primary)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fs(12.0))
                .text_color(palette.text_muted)
                .child(value.to_owned()),
        )
}

fn setting_toggle_row(
    title: &str,
    subtitle: &str,
    id: &'static str,
    checked: bool,
    palette: &T3Palette,
    on_change: impl Fn(bool, &mut App) + 'static,
) -> impl IntoElement {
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
                        .text_size(palette.fs(13.5))
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(palette.fs(12.0))
                        .text_color(palette.text_muted)
                        .child(subtitle.to_owned()),
                ),
        )
        .child(
            Switch::new(id)
                .checked(checked)
                .on_change(move |v, _, cx| on_change(*v, cx)),
        )
}

fn metric_col(label: &str, value: &str, palette: &T3Palette) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(palette.fs(11.5))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fs(18.0))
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
        .min_w_0()
        .cursor_pointer()
        .p_3()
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
                        .text_size(palette.fs(13.0))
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
                .text_size(palette.fs(12.0))
                .text_color(palette.text_muted)
                .child(subtitle.to_owned()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_abuse_redlines_block_antigravity_reverse_proxy() {
        assert_eq!(ANTI_ABUSE_TOOLTIP, "QioQio 不支持滥用");
        assert!(
            PROVIDER_TEMPLATES
                .iter()
                .any(|t| t.id == "antigravity-reverse-proxy" && t.abuse_blocked),
            "Antigravity reverse-proxy template must remain disabled"
        );
        assert!(
            BLOCKED_ABUSE_CHANNELS
                .iter()
                .any(|c| c.id == "antigravity-reverse-proxy"),
            "Antigravity reverse-proxy must be listed in blocked channels"
        );
        assert!(
            !PROVIDER_TEMPLATES[0].abuse_blocked,
            "default provider template must remain a compliant API provider"
        );
    }
}
