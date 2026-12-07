use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::domain::{ContextChipKind, ThemeFamily, ThemePreference, ToastLevel, UiDensity};
use crate::i18n::{LanguagePreference, Locale, UiText, t, tr};
use crate::infra::config::{
    CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN,
    WindowCloseBehavior,
};
use crate::infra::env_check::{EnvCheckCategory, EnvCheckSeverity};
use crate::infra::http_client::GatewayProviderSummary;
use crate::infra::service::AgentBackend;
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{
    AppState, DeleteConfirmTarget, IntegrationsTab, PrimaryMode, ProviderModalTab, ResourcesTab,
    SettingsTab,
};
use crate::theme::{
    CodeThemePreference, T3Palette, apply_t3_theme_resolved, available_mono_fonts,
    resolve_mono_font_family,
};
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, code_theme_mini_swatch,
    icon_button, numeric_stepper, segmented_control, select_menu_row, select_trigger,
};
use crate::ui::messages_timeline::render_treesitter_code_card;
use crate::ui::provider_modal::{ANTI_ABUSE_TOOLTIP, BLOCKED_ABUSE_CHANNELS, PROVIDER_TEMPLATES};

const SETTINGS_CODE_PREVIEW_SNIPPET: &str = r#"/// Independent TextMate syntax preview
pub fn route_turn(agent: &str, effort: Option<&str>) -> bool {
    let is_supported = matches!(agent, "native" | "claude-code" | "codex");
    if let Some(level) = effort {
        println!("routing {agent} with effort={level}");
    }
    is_supported
}"#;

/// Interactive GPUI `InputState` handles owned by `DesktopShell` and passed into M4.2 views.
pub struct WorkspaceViewInputs<'a> {
    pub provider_name: &'a Entity<InputState>,
    pub provider_url: &'a Entity<InputState>,
    pub add_provider_key: &'a Entity<InputState>,
    pub provider_key: &'a Entity<InputState>,
    pub provider_search: &'a Entity<InputState>,
    pub oauth_code: &'a Entity<InputState>,
    pub dry_run_model: &'a Entity<InputState>,
    pub remote_ws_url: &'a Entity<InputState>,
    pub remote_ws_token: &'a Entity<InputState>,
}

fn friendly_protocol(proto: &str, locale: Locale) -> &'static str {
    match proto.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "Anthropic API",
        "openai-compat" | "openai_compat" | "openai" => {
            tr(locale, "OpenAI-compatible", "OpenAI 兼容")
        }
        "google" | "gemini" => "Gemini API",
        _ => tr(locale, "Custom API", "自定义 API"),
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
        .w(px(36.0))
        .h(px(36.0))
        .flex_shrink_0()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .items_center()
        .justify_center()
        .child(render_brand_icon(brand, palette.icon(17.5), palette))
}

/// Horizontal underline sub-tabs rendered inside centered flat settings/resources/integrations pages.
fn render_page_subtabs<T: Copy + PartialEq + 'static>(
    title: &'static str,
    items: &[(T, &'static str)],
    active: T,
    palette: &T3Palette,
    on_select: impl Fn(T, &mut App) + Clone + 'static,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_6()
        .border_b_1()
        .border_color(palette.border_subtle)
        .children(items.iter().map(|&(item, label)| {
            let selected = item == active;
            let cb = on_select.clone();
            div()
                .id(ElementId::Name(format!("subnav-{title}-{label}").into()))
                .cursor_pointer()
                .pb_2p5()
                .border_b_2()
                .border_color(if selected {
                    palette.accent
                } else {
                    gpui_kit::transparent_black()
                })
                .text_size(palette.fonts.sm)
                .font_weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if selected {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .hover(|s| s.text_color(palette.text_primary))
                .on_click(move |_, _, cx| cb(item, cx))
                .child(label)
                .test_support()
        }))
}

/// Flat hairline-separated list container (zero rounded box / card-in-card borders).
fn settings_group_card(palette: &T3Palette) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .min_w_0()
        .border_t_1()
        .border_color(palette.border_subtle)
}

fn flat_section_heading(title: &str, subtitle: Option<&str>, palette: &T3Palette) -> impl IntoElement {
    v_flex()
        .gap_1()
        .pb_1()
        .child(
            div()
                .text_size(palette.fs(22.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .when_some(subtitle, |this, sub| {
            this.child(
                div()
                    .text_size(palette.fonts.xs)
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
    let cred_modal_open = store.credential_scan_modal_open;
    let detected_creds = store.detected_local_credentials.clone();
    let scanning_creds = store.scanning_local_credentials;
    let test_results = store.provider_test_results.clone();
    let live_subs = store.live_subscriptions.clone();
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
    let st_dry_run = app_state.clone();
    let st_usage_refresh = app_state.clone();

    let name_in = inputs.provider_name.clone();
    let url_in = inputs.provider_url.clone();
    let add_key_in = inputs.add_provider_key.clone();
    let key_in = inputs.provider_key.clone();
    let prov_search_in = inputs.provider_search.clone();
    let prov_search_query = store.provider_search_query.trim().to_ascii_lowercase();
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
                .px_10()
                .py_8()
                .overflow_y_scrollbar()
                .id("resources-main-scroll")
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(940.0))
                        .mx_auto()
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
                                let conn_sub = match &live_gw {
                                    Some(_) => t(locale, UiText::ProvidersConnectedSub).to_owned(),
                                    None => t(locale, UiText::ProvidersDisconnectedSub).to_owned(),
                                };
                                let st_start_gw = app_state.clone();
                                let st_scan_creds = app_state.clone();
                                let st_open_scan_banner = app_state.clone();
                                let gw_disconnected = live_gw.is_none();
                                let tpl_name_in = name_in.clone();
                                let tpl_url_in = url_in.clone();
                                let tpl_key_in = add_key_in.clone();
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
                                                            ControlTone::Primary,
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
                                                                st_toggle_add.update(cx, |s, cx| {
                                                                    s.store.add_provider_open = true;
                                                                    s.store.editing_provider_id = None;
                                                                    s.store.provider_modal_tab =
                                                                        ProviderModalTab::ApiKey;
                                                                    s.store.add_provider_template = 0;
                                                                    s.store.add_provider_protocol =
                                                                        tpl.protocol.to_owned();
                                                                    s.store.add_provider_error = None;
                                                                    s.store.provider_modal_test_result = None;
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
                                                .rounded_xl()
                                                .bg(palette.bg_surface)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .child(
                                                            Icon::new(LucideIcon::Sparkles)
                                                                .size(palette.icon(14.0))
                                                                .text_color(palette.accent),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(palette.text_secondary)
                                                                .truncate()
                                                                .child(format!(
                                                                    "{} ({unimported_count})",
                                                                    t(locale, UiText::ProvidersDetectedTitle)
                                                                )),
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
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.danger)
                                            .child(err)
                                    }))
                                    // Flat bottom-bordered Search Bar + Filtered Provider List
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_2p5()
                                            .py_2()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .child(
                                                Icon::new(LucideIcon::Search)
                                                    .size(palette.icon(14.5))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        Input::new(&prov_search_in)
                                                            .small()
                                                            .appearance(false),
                                                    ),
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

                                        v_flex()
                                            .when(filtered_providers.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_6()
                                                        .text_size(palette.fonts.sm)
                                                        .text_color(palette.text_muted)
                                                        .child(t(locale, UiText::ProvidersEmptyHint)),
                                                )
                                            })
                                            .children(filtered_providers.into_iter().map(|prov| {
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
                                                let (dot_color, status_text) = if !prov.enabled {
                                                    (
                                                        palette.text_muted,
                                                        tr(locale, "Disabled", "已停用").to_owned(),
                                                    )
                                                } else if prov.health.eq_ignore_ascii_case("down") {
                                                    (
                                                        palette.danger,
                                                        tr(locale, "Unreachable", "不可达")
                                                            .to_owned(),
                                                    )
                                                } else if prov.key_stored {
                                                    let latency = prov
                                                        .p50
                                                        .map(|ms| format!(" · {:.0} ms", ms))
                                                        .unwrap_or_default();
                                                    (
                                                        palette.success,
                                                        match locale {
                                                            Locale::ZhCn => {
                                                                format!("密钥链就绪{latency}")
                                                            }
                                                            Locale::EnUs => {
                                                                format!("Keychain ready{latency}")
                                                            }
                                                        },
                                                    )
                                                } else if prov.is_local() {
                                                    (
                                                        palette.success,
                                                        tr(
                                                            locale,
                                                            "Local · No key needed",
                                                            "本地服务 · 无需密钥",
                                                        )
                                                        .to_owned(),
                                                    )
                                                } else {
                                                    (
                                                        palette.warning,
                                                        tr(locale, "API key needed", "需要 API 密钥")
                                                            .to_owned(),
                                                    )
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
                                                            .flex_1()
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
                                                            .child(
                                                                div()
                                                                    .w(px(6.0))
                                                                    .h(px(6.0))
                                                                    .rounded_full()
                                                                    .bg(dot_color),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fonts.xs)
                                                                    .text_color(palette.text_secondary)
                                                                    .child(status_text),
                                                            )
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
                                                                    let p = prov_for_edit.clone();
                                                                    edit_name_in.update(cx, |i, cx| {
                                                                        i.set_value(p.display_name(), window, cx);
                                                                    });
                                                                    edit_url_in.update(cx, |i, cx| {
                                                                        i.set_value(&p.base_url, window, cx);
                                                                    });
                                                                    edit_key_in.update(cx, |i, cx| {
                                                                        i.set_value("", window, cx);
                                                                    });
                                                                    st_edit_row.update(cx, |s, cx| {
                                                                        s.store.editing_provider_id =
                                                                            Some(p.id.clone());
                                                                        s.store.provider_modal_tab =
                                                                            if p.is_local() {
                                                                                ProviderModalTab::LocalServer
                                                                            } else {
                                                                                ProviderModalTab::ApiKey
                                                                            };
                                                                        s.store.add_provider_protocol =
                                                                            p.protocol.clone();
                                                                        s.store.add_provider_error = None;
                                                                        s.store.provider_modal_test_result =
                                                                            None;
                                                                        s.store.add_provider_open = true;
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            )
                                                            .child(
                                                                icon_button(
                                                                    ElementId::Name(
                                                                        format!("res-prov-del-{}", prov.id).into(),
                                                                    ),
                                                                    LucideIcon::Trash,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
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
                                                                }),
                                                            )
                                                            .child(
                                                                Icon::new(LucideIcon::ChevronRight)
                                                                    .size(palette.icon(13.0))
                                                                    .text_color(palette.text_muted),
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
                                                        .child(t(locale, UiText::ProvidersSubscriptionsEmpty)),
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
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fonts.micro)
                                                                            .text_color(palette.success)
                                                                            .child(format!("{:?}", sub.auth_status)),
                                                                    )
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
                                                        action_button(
                                                            "res-proxy-copy-openai",
                                                            t(locale, UiText::ProvidersProxyCopyOpenAi),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(openai_env.clone()),
                                                            );
                                                            st_copy_oai.update(cx, |s, cx| {
                                                                s.store.push_toast(
                                                                    ToastLevel::Success,
                                                                    tr(
                                                                        locale,
                                                                        "Copied OpenAI proxy env vars",
                                                                        "已复制 OpenAI 代理环境变量",
                                                                    ),
                                                                    None,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "res-proxy-copy-anthropic",
                                                            t(locale, UiText::ProvidersProxyCopyAnthropic),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(anthropic_env.clone()),
                                                            );
                                                            st_copy_ant.update(cx, |s, cx| {
                                                                s.store.push_toast(
                                                                    ToastLevel::Success,
                                                                    tr(
                                                                        locale,
                                                                        "Copied Anthropic proxy env vars",
                                                                        "已复制 Anthropic 代理环境变量",
                                                                    ),
                                                                    None,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "res-proxy-copy-curl",
                                                            t(locale, UiText::ProvidersProxyCopyCurl),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(curl_cmd.clone()),
                                                                );
                                                                st_copy_curl.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        tr(
                                                                            locale,
                                                                            "Copied curl test command",
                                                                            "已复制 curl 测试命令",
                                                                        ),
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
                            ResourcesTab::Routing => {
                                let dry_in_run = dry_in.clone();
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        t(locale, UiText::RoutingTitle),
                                        Some(t(locale, UiText::RoutingSub)),
                                        palette,
                                    ))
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
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .w(px(280.0))
                                                            .child(Input::new(&dry_in).small()),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "res-dry-run-btn",
                                                            tr(locale, "Test Route", "测试路由"),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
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
                                                    .child(match locale {
                                                        Locale::ZhCn => {
                                                            format!("路由规则 ({})", live_rules.len())
                                                        }
                                                        Locale::EnUs => {
                                                            format!("Routing Rules ({})", live_rules.len())
                                                        }
                                                    }),
                                            )
                                            .when(live_rules.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(13.0))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            locale,
                                                            "No routing rules loaded from qioqiod.",
                                                            "尚未从 qioqiod 加载路由规则。",
                                                        )),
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
                                                                    tr(
                                                                        locale,
                                                                        "Disable rule",
                                                                        "停用规则",
                                                                    )
                                                                } else {
                                                                    tr(
                                                                        locale,
                                                                        "Enable rule",
                                                                        "启用规则",
                                                                    )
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
                                                                PopupMenuItem::new(tr(
                                                                    locale,
                                                                    "Copy rule ID",
                                                                    "复制规则 ID",
                                                                ))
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
                                                                                tr(
                                                                                    locale,
                                                                                    "Copied rule ID",
                                                                                    "已复制规则 ID",
                                                                                ),
                                                                                None,
                                                                            );
                                                                            cx.notify();
                                                                        });
                                                                    }),
                                                            );
                                                        if !is_default {
                                                            m = m.separator().item(
                                                                PopupMenuItem::new(tr(
                                                                    locale,
                                                                    "Delete rule",
                                                                    "删除规则",
                                                                ))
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
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "模型目录 ({})",
                                                                live_catalog.len()
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Model Catalog ({})",
                                                                live_catalog.len()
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
                                    .map(|c| match locale {
                                        Locale::ZhCn => format!(
                                            "已计费 {} / {} 次请求（绝不伪造未定价调用费用）。",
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
                                    });
                                let mut prov_counts: std::collections::BTreeMap<String, usize> =
                                    std::collections::BTreeMap::new();
                                for req in &live_requests {
                                    let p = if req.provider.trim().is_empty() {
                                        "direct".to_owned()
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
                                            .justify_between()
                                            .items_center()
                                            .child(flat_section_heading(
                                                t(locale, UiText::UsageTitle),
                                                Some(&coverage),
                                                palette,
                                            ))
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
                                    )
                                    // 4 KPI Summary Cards
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_3()
                                            .child(metric_col(t(locale, UiText::UsageRequests), &reqs.to_string(), palette))
                                            .child(metric_col(t(locale, UiText::UsageInputTokens), &tin.to_string(), palette))
                                            .child(metric_col(t(locale, UiText::UsageOutputTokens), &tout.to_string(), palette))
                                            .child(metric_col(t(locale, UiText::UsageErrors), &errs.to_string(), palette)),
                                    )
                                    // Proportional provider bar breakdown (when telemetry exists)
                                    .when(!prov_counts.is_empty(), |col| {
                                        col.child(
                                            settings_group_card(palette)
                                                .py_3()
                                                .gap_2()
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
                                                    .child(format!(
                                                        "{} ({})",
                                                        t(locale, UiText::UsageRecentRequests),
                                                        live_requests.len()
                                                    )),
                                            )
                                            .when(live_requests.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .py_4()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(t(locale, UiText::UsageEmpty)),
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
                row.child(render_provider_inspector(
                    app_state,
                    prov,
                    &key_in,
                    test_res,
                    locale,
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
                                .p_4()
                                .gap_3()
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
                                        .unwrap_or(tr(locale, "unknown", "未知")),
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Provider", "供应商"),
                                    if req.provider.trim().is_empty() {
                                        tr(locale, "direct", "直连")
                                    } else {
                                        req.provider.as_str()
                                    },
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Strategy", "路由策略"),
                                    &format!("{:?}", req.strategy),
                                    palette,
                                ))
                                .child(detail_kv(
                                    tr(locale, "Status", "状态"),
                                    &format!("{:?}", req.status),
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

fn render_provider_inspector(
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
    let acp_model_counts: std::collections::HashMap<AgentBackend, usize> = acp_backends
        .iter()
        .map(|i| (i.backend, store.acp_probed_model_count(i.backend)))
        .collect();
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

    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px_10()
        .py_8()
        .overflow_y_scrollbar()
        .id("integrations-main-scroll")
        .child(
            v_flex()
                .w_full()
                .max_w(px(940.0))
                .mx_auto()
                .gap_6()
                .child(render_page_subtabs(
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
                                                        t(int_locale, UiText::AcpAgentsTitle),
                                                        Some(t(int_locale, UiText::AcpAgentsSub)),
                                                        palette,
                                                    ))
                                                    .child(
                                                        action_button(
                                                            "int-acp-rescan",
                                                            t(int_locale, UiText::AcpRescanPath),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                                st_rescan_acp.update(cx, |s, cx| {
                                                                    s.refresh_local_acp_backends(cx);
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                settings_group_card(palette)
                                                    .children(acp_backends.into_iter().map(|item| {
                                                        let b = item.backend;
                                                        let is_active = b == active_backend;
                                                        let model_count = acp_model_counts.get(&b).copied().unwrap_or(0);
                                                        let st_use = app_state.clone();
                                                        let st_reprobe = app_state.clone();
                                                        let (dot_color, status_text) = if item.installed {
                                                            (
                                                                palette.success,
                                                                tr(int_locale, "Installed", "已安装"),
                                                            )
                                                        } else if item.via_npx_fallback {
                                                            (
                                                                palette.warning,
                                                                tr(
                                                                    int_locale,
                                                                    "npx fallback",
                                                                    "npx 回退可用",
                                                                ),
                                                            )
                                                        } else {
                                                            (
                                                                palette.text_muted,
                                                                tr(
                                                                    int_locale,
                                                                    "Not installed",
                                                                    "未安装",
                                                                ),
                                                            )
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
                                                                            .w(px(36.0))
                                                                            .h(px(36.0))
                                                                            .flex_shrink_0()
                                                                            .rounded_lg()
                                                                            .bg(palette.bg_surface)
                                                                            .border_1()
                                                                            .border_color(palette.border)
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .child(render_agent_runtime_icon(
                                                                                b,
                                                                                palette.icon(17.5),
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
                                                            .child(
                                                                h_flex()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .flex_shrink_0()
                                                                    .when(b != AgentBackend::Native && model_count > 0, |r| {
                                                                        r.child(
                                                                            div()
                                                                                .id(ElementId::Name(
                                                                                    format!("int-acp-models-{b:?}").into(),
                                                                                ))
                                                                                .px_1()
                                                                                .text_size(palette.fonts.micro)
                                                                                .text_color(palette.text_muted)
                                                                                .child(format!(
                                                                                    "{model_count} {}",
                                                                                    t(int_locale, UiText::AcpModelsReady)
                                                                                ))
                                                                                .test_support(),
                                                                        )
                                                                    })
                                                                    .when(b != AgentBackend::Native, |r| {
                                                                        r.child(
                                                                            action_button(
                                                                                ElementId::Name(
                                                                                    format!("int-acp-reprobe-{b:?}").into(),
                                                                                ),
                                                                                t(int_locale, UiText::AcpReprobeModels),
                                                                                ControlTone::Secondary,
                                                                                ControlSize::Compact,
                                                                                palette,
                                                                            )
                                                                            .on_click(move |_, _, cx| {
                                                                                st_reprobe.update(cx, |s, cx| {
                                                                                    s.probe_acp_models_for_backend(b, true, cx);
                                                                                });
                                                                            }),
                                                                        )
                                                                    })
                                                                    .child(if is_active {
                                                                        div()
                                                                            .px_2()
                                                                            .text_size(palette.fs(12.0))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.accent)
                                                                            .child(t(int_locale, UiText::AcpActive))
                                                                            .into_any_element()
                                                                    } else {
                                                                        action_button(
                                                                            ElementId::Name(
                                                                                format!("int-acp-use-{b:?}").into(),
                                                                            ),
                                                                            t(int_locale, UiText::AcpUse),
                                                                            ControlTone::Ghost,
                                                                            ControlSize::Compact,
                                                                            palette,
                                                                        )
                                                                        .on_click(move |_, _, cx| {
                                                                            st_use.update(cx, |s, cx| {
                                                                                if s.store.request_agent_backend_switch(b) {
                                                                                    s.probe_acp_models_for_backend(b, false, cx);
                                                                                }
                                                                                cx.notify();
                                                                            });
                                                                        })
                                                                        .into_any_element()
                                                                    }),
                                                            )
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
                                                        tr(
                                                            int_locale,
                                                            "Observed Local Tools",
                                                            "已观测的本地工具",
                                                        ),
                                                        Some(tr(
                                                            int_locale,
                                                            "Discovered local CLI, Desktop, and Web AI tools observed by qioqiod.",
                                                            "qioqiod 自动探测到的本地 CLI、桌面端与 Web AI 工具。",
                                                        )),
                                                        palette,
                                                    ))
                                                    .child(
                                                        action_button(
                                                            "int-agents-refresh",
                                                            tr(
                                                                int_locale,
                                                                "Refresh",
                                                                "刷新",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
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
                                                                .child(tr(
                                                                    int_locale,
                                                                    "No external agents discovered by qioqiod yet.",
                                                                    "qioqiod 暂未发现外部 Agent。",
                                                                )),
                                                        )
                                                    })
                                                    .children(agents.into_iter().map(|agent| {
                                                        let state_text = if agent.running {
                                                            tr(int_locale, "Running", "运行中")
                                                        } else if agent.executable_exists.unwrap_or(false) {
                                                            tr(int_locale, "Installed", "已安装")
                                                        } else {
                                                            tr(
                                                                int_locale,
                                                                "Config detected",
                                                                "检测到配置",
                                                            )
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
                                                tr(int_locale, "Skills & MCP", "技能与 MCP"),
                                                Some(tr(
                                                    int_locale,
                                                    "Local SKILL.md skills ($skill in Composer) and MCP servers governed by qioqiod.",
                                                    "由 qioqiod 管理的本地 SKILL.md 技能（输入 `$skill` 调用）与 MCP 服务器。",
                                                )),
                                                palette,
                                            ))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "int-local-skills-rescan",
                                                            tr(
                                                                int_locale,
                                                                "Re-scan Local",
                                                                "重扫本地目录",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_rescan_local.update(cx, |s, cx| {
                                                                s.store.refresh_local_skills();
                                                                let n = s.store.local_skills.len();
                                                                s.store.push_toast(
                                                                    ToastLevel::Info,
                                                                    match int_locale {
                                                                        Locale::ZhCn => format!(
                                                                            "已发现 {n} 个本地技能"
                                                                        ),
                                                                        Locale::EnUs => format!(
                                                                            "Found {n} local skill(s)"
                                                                        ),
                                                                    },
                                                                    None,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "int-caps-scan",
                                                            tr(
                                                                int_locale,
                                                                "Scan Gateway",
                                                                "扫描网关能力",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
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
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "本地工作区技能 ({})",
                                                            local_skills.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Local Workspace Skills ({})",
                                                            local_skills.len()
                                                        ),
                                                    }),
                                            )
                                            .when(local_skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No local SKILL.md files detected under workspace `skills/`, `.qioqio/skills/`, or `$QIOQIO_HOME/skills/`.",
                                                            "在工作区 `skills/`、`.qioqio/skills/` 或 `$QIOQIO_HOME/skills/` 下未检测到 SKILL.md 文件。",
                                                        )),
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
                                                        action_button(
                                                            ElementId::Name(
                                                                format!("int-attach-sk-{}", sk.name).into(),
                                                            ),
                                                            tr(
                                                                int_locale,
                                                                "Attach $skill",
                                                                "附加 $skill",
                                                            ),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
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
                                                                    match int_locale {
                                                                        Locale::ZhCn => {
                                                                            format!("已附加 ${name}")
                                                                        }
                                                                        Locale::EnUs => format!(
                                                                            "Attached ${name}"
                                                                        ),
                                                                    },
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
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "网关发现的技能 ({})",
                                                            skills.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Gateway Discovered Skills ({})",
                                                            skills.len()
                                                        ),
                                                    }),
                                            )
                                            .when(skills.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No Gateway-indexed skills yet. Click Scan Gateway when qioqiod is running.",
                                                            "暂未索引到网关技能，请在 qioqiod 运行后点击“扫描网关能力”。",
                                                        )),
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
                                                    .child(match int_locale {
                                                        Locale::ZhCn => {
                                                            format!("MCP 服务器 ({})", mcps.len())
                                                        }
                                                        Locale::EnUs => {
                                                            format!("MCP Servers ({})", mcps.len())
                                                        }
                                                    }),
                                            )
                                            .when(mcps.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .py_3()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            int_locale,
                                                            "No MCP servers detected.",
                                                            "未检测到 MCP 服务器。",
                                                        )),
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
                                    .map(|ep| match int_locale {
                                        Locale::ZhCn => {
                                            format!("已连接 {} · 等待配对", ep.base_url)
                                        }
                                        Locale::EnUs => {
                                            format!("Connected to {} · Ready for pairing", ep.base_url)
                                        }
                                    });
                                let st_ext_start = app_state.clone();
                                v_flex()
                                .gap_4()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(flat_section_heading(
                                            tr(int_locale, "Browser Extension", "浏览器扩展"),
                                            Some(tr(
                                                int_locale,
                                                "MV3 web AI bridge with explicit user pairing and opt-in workspace disclosure.",
                                                "支持显式用户配对与按需工作区授权的 MV3 网页 AI 桥接扩展。",
                                            )),
                                            palette,
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .when(gw_endpoint_label.is_none(), |row| {
                                                    row.child(
                                                        action_button(
                                                            "int-ext-start-gw",
                                                            tr(
                                                                int_locale,
                                                                "Start qioqiod",
                                                                "启动 qioqiod",
                                                            ),
                                                            ControlTone::Primary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_ext_start.update(cx, |s, cx| {
                                                                s.start_or_connect_qioqiod(cx);
                                                            });
                                                        }),
                                                    )
                                                })
                                                .child(
                                                    action_button(
                                                        "int-ext-refresh",
                                                        tr(int_locale, "Refresh", "刷新"),
                                                        ControlTone::Secondary,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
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
                                            tr(
                                                int_locale,
                                                "qioqiod is not connected. Start qioqiod before pairing the Chrome extension.",
                                                "qioqiod 尚未连接，请先启动 qioqiod 再配对 Chrome 扩展。",
                                            )
                                            .to_owned()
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
                                                    .child(tr(
                                                        int_locale,
                                                        "No pending browser extension pairing requests. Start pairing from the QioQio Chrome extension to approve here.",
                                                        "暂无待审批的浏览器扩展配对请求。在 QioQio Chrome 扩展中发起配对后可在此批准。",
                                                    )),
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
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!("ext-ok-{}", sess.pair_id).into(),
                                                                ),
                                                                tr(
                                                                    int_locale,
                                                                    "Approve",
                                                                    "批准",
                                                                ),
                                                                ControlTone::Primary,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let id = pid_ok.clone();
                                                                st_ok.update(cx, |s, cx| {
                                                                    s.decide_extension_pair(id, true, cx);
                                                                });
                                                            }),
                                                        )
                                                        .child(
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!("ext-no-{}", sess.pair_id).into(),
                                                                ),
                                                                tr(
                                                                    int_locale,
                                                                    "Reject",
                                                                    "拒绝",
                                                                ),
                                                                ControlTone::Danger,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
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
                                    tr(int_locale, "Endpoints & Bypass", "端点与直连绕过"),
                                    Some(tr(
                                        int_locale,
                                        "Registered LLM endpoint allowlist and passthrough bypass domains.",
                                        "已注册的模型端点白名单与直连透传绕过域名。",
                                    )),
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
                                                .child(match int_locale {
                                                    Locale::ZhCn => format!(
                                                        "LLM 端点 ({})",
                                                        endpoints.len()
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "LLM Endpoints ({})",
                                                        endpoints.len()
                                                    ),
                                                }),
                                        )
                                        .when(endpoints.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .py_3()
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(tr(
                                                        int_locale,
                                                        "No endpoints loaded from qioqiod.",
                                                        "尚未从 qioqiod 加载端点。",
                                                    )),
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
                                                            tr(
                                                                int_locale,
                                                                "Disable endpoint",
                                                                "停用端点",
                                                            )
                                                        } else {
                                                            tr(
                                                                int_locale,
                                                                "Enable endpoint",
                                                                "启用端点",
                                                            )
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
                                                        PopupMenuItem::new(tr(
                                                            int_locale,
                                                            "Copy hosts",
                                                            "复制域名列表",
                                                        ))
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
                                                                        tr(
                                                                            int_locale,
                                                                            "Copied endpoint hosts",
                                                                            "已复制端点域名",
                                                                        ),
                                                                        None,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .separator()
                                                    .item(
                                                        PopupMenuItem::new(tr(
                                                            int_locale,
                                                            "Delete custom endpoint",
                                                            "删除自定义端点",
                                                        ))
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
                                                    .child(match int_locale {
                                                        Locale::ZhCn => format!(
                                                            "全局绕过主机 ({})",
                                                            snap.global.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Global Bypass Hosts ({})",
                                                            snap.global.len()
                                                        ),
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .py_2p5()
                                                    .border_t_1()
                                                    .border_color(palette.border_subtle)
                                                    .text_size(palette.fs(12.5))
                                                    .text_color(palette.text_secondary)
                                                    .child(if snap.global.is_empty() {
                                                        tr(
                                                            int_locale,
                                                            "No global bypass hosts configured.",
                                                            "未配置全局绕过主机。",
                                                        )
                                                        .to_owned()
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
                                                                    tr(
                                                                        int_locale,
                                                                        "Active",
                                                                        "已启用",
                                                                    )
                                                                } else {
                                                                    tr(
                                                                        int_locale,
                                                                        "Disabled",
                                                                        "已停用",
                                                                    )
                                                                }),
                                                        )
                                                        .context_menu(move |menu, _, _| {
                                                            let st_rm = st_b.clone();
                                                            let id_rm = bid.clone();
                                                            menu.item(
                                                                PopupMenuItem::new(tr(
                                                                    int_locale,
                                                                    "Remove bypass rule",
                                                                    "移除绕过规则",
                                                                ))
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
    let st_light = app_state.clone();
    let st_night = app_state.clone();
    let st_qio = app_state.clone();
    let st_density = app_state.clone();
    let st_cp = app_state.clone();
    let st_dev_tools = app_state.clone();
    let st_refresh = app_state.clone();
    let st_restore = app_state.clone();
    let st_retake = app_state.clone();
    let st_offline_rec = app_state.clone();
    let st_restart_svc = app_state.clone();
    let st_diag = app_state.clone();
    let mono_fonts = available_mono_fonts(cx);
    let projects_snapshot = store.projects.clone();
    let threads_snapshot = store.threads.clone();

    let locale = store.active_locale();
    let subnav_items: Vec<(SettingsTab, &'static str)> = SettingsTab::ALL
        .into_iter()
        .map(|tab| (tab, tab.label_for(locale)))
        .collect();

    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px_10()
        .py_8()
        .overflow_y_scrollbar()
        .id("settings-main-scroll")
        .child(
            v_flex()
                .w_full()
                .max_w(px(940.0))
                .mx_auto()
                .gap_6()
                .child(render_page_subtabs(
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
                .child(match active_tab {
                    SettingsTab::General | SettingsTab::Appearance => {
                        let theme_family = cfg.theme_mode.family();
                        let next_qio_pref = match cfg.theme_mode {
                            ThemePreference::QioQioCream
                            | ThemePreference::QioQioMidnight
                            | ThemePreference::System => cfg.theme_mode,
                            ThemePreference::Light => ThemePreference::QioQioCream,
                            ThemePreference::Dark => ThemePreference::QioQioMidnight,
                        };
                        v_flex()
                            .gap_6()
                            .child(flat_section_heading(
                                t(locale, UiText::SettingsGeneralTitle),
                                Some(t(locale, UiText::SettingsGeneralSub)),
                                palette,
                            ))
                            // 3-Family Theme Grid: Light / Night / QioQio Signature
                            .child(
                                v_flex()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::SettingsThemeSectionTitle)),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_stretch()
                                            .gap_3()
                                            .child(theme_option(
                                                "light",
                                                t(locale, UiText::SettingsThemeClassicLight),
                                                rgb(0xFFFFFF).into(),
                                                rgb(0xF5F5F5).into(),
                                                rgb(0x202124).into(),
                                                rgb(0xDADCE0).into(),
                                                theme_family == ThemeFamily::Light,
                                                palette,
                                                move |cx| {
                                                    st_light.update(cx, |s, cx| {
                                                        s.store.set_theme_mode(ThemePreference::Light);
                                                        cx.notify();
                                                    });
                                                    apply_t3_theme_resolved(
                                                        ThemePreference::Light.resolve(system_is_dark),
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .child(theme_option(
                                                "night",
                                                t(locale, UiText::SettingsThemeClassicNight),
                                                rgb(0x08090A).into(),
                                                rgb(0x101112).into(),
                                                rgb(0xE4E5E8).into(),
                                                rgb(0x353638).into(),
                                                theme_family == ThemeFamily::Night,
                                                palette,
                                                move |cx| {
                                                    st_night.update(cx, |s, cx| {
                                                        s.store.set_theme_mode(ThemePreference::Dark);
                                                        cx.notify();
                                                    });
                                                    apply_t3_theme_resolved(
                                                        ThemePreference::Dark.resolve(system_is_dark),
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .child(theme_option(
                                                "qioqio",
                                                t(locale, UiText::SettingsThemeQioQio),
                                                rgb(0xFAF7F2).into(),
                                                rgb(0xF1ECE5).into(),
                                                rgb(0x326DA0).into(),
                                                rgb(0xDCD3C9).into(),
                                                theme_family == ThemeFamily::QioQio,
                                                palette,
                                                move |cx| {
                                                    st_qio.update(cx, |s, cx| {
                                                        s.store.set_theme_mode(next_qio_pref);
                                                        cx.notify();
                                                    });
                                                    apply_t3_theme_resolved(
                                                        next_qio_pref.resolve(system_is_dark),
                                                        cx,
                                                    );
                                                },
                                            )),
                                    ),
                            )
                            // Conditional QioQio Brand Appearance Variant (Cream / Midnight / Follow System)
                            .when(theme_family == ThemeFamily::QioQio, |col| {
                                col.child(
                                    h_flex()
                                        .w_full()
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
                                                        .child(t(locale, UiText::SettingsBrandVariantLabel)),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child(t(locale, UiText::SettingsBrandVariantDesc)),
                                                ),
                                        )
                                        .child({
                                            let selected_idx = match cfg.theme_mode {
                                                ThemePreference::QioQioCream => 0,
                                                ThemePreference::QioQioMidnight => 1,
                                                _ => 2,
                                            };
                                            let st_seg = app_state.clone();
                                            segmented_control(
                                                "set-theme-variant-seg",
                                                vec![
                                                    SegmentedOption {
                                                        id: ElementId::Name("set-theme-variant-cream".into()),
                                                        label: "Cream".into(),
                                                        icon: None,
                                                    },
                                                    SegmentedOption {
                                                        id: ElementId::Name("set-theme-variant-midnight".into()),
                                                        label: "Midnight".into(),
                                                        icon: None,
                                                    },
                                                    SegmentedOption {
                                                        id: ElementId::Name("set-theme-variant-system".into()),
                                                        label: t(locale, UiText::SettingsThemeSystem).into(),
                                                        icon: None,
                                                    },
                                                ],
                                                selected_idx,
                                                ControlSize::Default,
                                                palette,
                                                move |idx, _, cx| {
                                                    let next_pref = match idx {
                                                        0 => ThemePreference::QioQioCream,
                                                        1 => ThemePreference::QioQioMidnight,
                                                        _ => ThemePreference::System,
                                                    };
                                                    st_seg.update(cx, |s, cx| {
                                                        s.store.set_theme_mode(next_pref);
                                                        cx.notify();
                                                    });
                                                    apply_t3_theme_resolved(
                                                        next_pref.resolve(system_is_dark),
                                                        cx,
                                                    );
                                                },
                                            )
                                        }),
                                )
                            })
                            .child(
                                settings_group_card(palette)
                                        // Language switcher row (System / English / 简体中文 — extensible Select dropdown)
                                        .child({
                                            let current_lang = cfg.language;
                                            let sys_resolved = LanguagePreference::System.resolve();
                                            let lang_label = move |pref: LanguagePreference| -> String {
                                                match pref {
                                                    LanguagePreference::System => format!(
                                                        "{} ({})",
                                                        t(locale, UiText::SettingsLanguageSystem),
                                                        sys_resolved.native_name()
                                                    ),
                                                    LanguagePreference::EnUs => "English".to_owned(),
                                                    LanguagePreference::ZhCn => "简体中文".to_owned(),
                                                }
                                            };
                                            let current_lang_label = lang_label(current_lang);
                                            let st_lang_pop = app_state.clone();
                                            let pal_lang = *palette;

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
                                                    Popover::new("set-lang-popover")
                                                        .anchor(Anchor::BottomRight)
                                                        .offset(px(4.0))
                                                        .p_0()
                                                        .overflow_hidden()
                                                        .trigger(select_trigger(
                                                            "set-lang-btn",
                                                            Some(
                                                                Icon::new(LucideIcon::Globe)
                                                                    .size(palette.controls.icon_sm)
                                                                    .text_color(palette.text_secondary)
                                                                    .into_any_element(),
                                                            ),
                                                            current_lang_label,
                                                            px(210.0),
                                                            palette,
                                                        ))
                                                        .content(move |_, _, cx| {
                                                            let pop = cx.entity();
                                                            v_flex()
                                                                .w(px(220.0))
                                                                .bg(pal_lang.bg_surface_elevated)
                                                                .p_1()
                                                                .gap_0p5()
                                                                .children(LanguagePreference::ALL.iter().copied().map(|pref| {
                                                                    let pop_row = pop.clone();
                                                                    let st_l = st_lang_pop.clone();
                                                                    let active = current_lang == pref;
                                                                    select_menu_row(
                                                                        ElementId::Name(
                                                                            format!("set-lang-{}", pref.id_slug()).into(),
                                                                        ),
                                                                        None,
                                                                        lang_label(pref),
                                                                        None,
                                                                        active,
                                                                        None,
                                                                        &pal_lang,
                                                                        move |window, cx| {
                                                                            st_l.update(cx, |s, cx| {
                                                                                s.store.set_language(pref);
                                                                                cx.notify();
                                                                            });
                                                                            pop_row.update(cx, |p, cx| p.dismiss(window, cx));
                                                                        },
                                                                    )
                                                                }))
                                                        }),
                                                )
                                                .test_support()
                                        })
                                        .child({
                                            let current_font = cfg.clamped_ui_font_size();
                                            let can_dec = current_font > UI_FONT_SIZE_MIN + 0.01;
                                            let can_inc = current_font < UI_FONT_SIZE_MAX - 0.01;
                                            let st_dec = app_state.clone();
                                            let st_inc = app_state.clone();
                                            h_flex()
                                                .py_3p5()
                                                .gap_4()
                                                .justify_between()
                                                .items_center()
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
                                                .child(numeric_stepper(
                                                    "set-font",
                                                    format!("{current_font:.0} px"),
                                                    can_dec,
                                                    can_inc,
                                                    palette,
                                                    move |_, cx| {
                                                        st_dec.update(cx, |s, cx| {
                                                            let next = (s.store.config.clamped_ui_font_size() - 1.0)
                                                                .round()
                                                                .clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
                                                            s.store.set_ui_font_size(next);
                                                            cx.notify();
                                                        });
                                                    },
                                                    move |_, cx| {
                                                        st_inc.update(cx, |s, cx| {
                                                            let next = (s.store.config.clamped_ui_font_size() + 1.0)
                                                                .round()
                                                                .clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
                                                            s.store.set_ui_font_size(next);
                                                            cx.notify();
                                                        });
                                                    },
                                                ))
                                        }),
                                )
                                .child(flat_section_heading(
                                    t(locale, UiText::SettingsCodeSectionTitle),
                                    Some(t(locale, UiText::SettingsCodeThemeDesc)),
                                    palette,
                                ))
                                .child({
                                    let code_pref = cfg.code_theme;
                                    let resolved_code = code_pref.resolve(palette.theme);
                                    let active_theme_pal = resolved_code.palette();
                                    let theme_btn_label = if code_pref == CodeThemePreference::Auto {
                                        format!(
                                            "{} · {}",
                                            t(locale, UiText::SettingsCodeThemeAuto),
                                            resolved_code.display_name()
                                        )
                                    } else {
                                        resolved_code.display_name().to_owned()
                                    };
                                    let current_mono = cfg.code_font_family.clone();
                                    let resolved_mono = resolve_mono_font_family(
                                        current_mono.as_deref(),
                                        cx,
                                    );
                                    let font_btn_label = if current_mono.is_none() {
                                        format!(
                                            "{} · {}",
                                            tr(locale, "Auto", "自动"),
                                            resolved_mono
                                        )
                                    } else {
                                        resolved_mono.to_owned()
                                    };
                                    let current_code_size = cfg.clamped_code_font_size();
                                    let st_ct = app_state.clone();
                                    let st_cf = app_state.clone();
                                    let pal_ct = *palette;
                                    let pal_cf = *palette;
                                    let fonts_for_pop = mono_fonts.clone();
                                    let preview_highlighter = SyntaxHighlighter::new();

                                    settings_group_card(palette)
                                        .child(
                                            h_flex()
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
                                                                .child(t(locale, UiText::SettingsCodeThemeLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(t(locale, UiText::SettingsCodeThemeDesc)),
                                                        ),
                                                )
                                                .child(
                                                    Popover::new("set-code-theme-popover")
                                                        .anchor(Anchor::BottomRight)
                                                        .offset(px(4.0))
                                                        .p_0()
                                                        .overflow_hidden()
                                                        .trigger(select_trigger(
                                                            "set-code-theme-btn",
                                                            Some(code_theme_mini_swatch(
                                                                active_theme_pal,
                                                                palette.border,
                                                            )),
                                                            theme_btn_label,
                                                            px(228.0),
                                                            palette,
                                                        ))
                                                        .content(move |_, _, cx| {
                                                            let pop = cx.entity();
                                                            v_flex()
                                                                .id("set-code-theme-scroll")
                                                                .w(px(276.0))
                                                                .max_h(px(340.0))
                                                                .overflow_y_scrollbar()
                                                                .bg(pal_ct.bg_surface_elevated)
                                                                .p_1()
                                                                .gap_0p5()
                                                                .children(CodeThemePreference::ALL.iter().copied().map(
                                                                    |pref| {
                                                                        let pop_row = pop.clone();
                                                                        let st_row = st_ct.clone();
                                                                        let selected = code_pref == pref;
                                                                        let resolved = pref.resolve(pal_ct.theme);
                                                                        let swatch_pal = resolved.palette();
                                                                        let title = if pref == CodeThemePreference::Auto {
                                                                            format!(
                                                                                "{} ({})",
                                                                                t(locale, UiText::SettingsCodeThemeAuto),
                                                                                resolved.display_name()
                                                                            )
                                                                        } else {
                                                                            pref.label_en().to_owned()
                                                                        };
                                                                        select_menu_row(
                                                                            ElementId::Name(
                                                                                format!("set-code-theme-{}", pref.id_slug()).into(),
                                                                            ),
                                                                            Some(code_theme_mini_swatch(
                                                                                swatch_pal,
                                                                                pal_ct.border,
                                                                            )),
                                                                            title,
                                                                            None,
                                                                            selected,
                                                                            None,
                                                                            &pal_ct,
                                                                            move |window, cx| {
                                                                                st_row.update(cx, |s, cx| {
                                                                                    s.store.set_code_theme(pref);
                                                                                    cx.notify();
                                                                                });
                                                                                pop_row.update(cx, |p, cx| p.dismiss(window, cx));
                                                                            },
                                                                        )
                                                                    },
                                                                ))
                                                        }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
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
                                                                .child(t(locale, UiText::SettingsCodeFontLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(tr(
                                                                    locale,
                                                                    "Applied to code blocks, diffs, file preview, inline code, and terminal.",
                                                                    "作用于代码块、代码差异、文件预览、行内代码与内置终端。",
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    Popover::new("set-code-font-popover")
                                                        .anchor(Anchor::BottomRight)
                                                        .offset(px(4.0))
                                                        .p_0()
                                                        .overflow_hidden()
                                                        .trigger(select_trigger(
                                                            "set-code-font-btn",
                                                            None,
                                                            font_btn_label,
                                                            px(228.0),
                                                            palette,
                                                        ))
                                                        .content(move |_, _, cx| {
                                                            let pop = cx.entity();
                                                            let is_auto = current_mono.is_none();
                                                            let pop_auto = pop.clone();
                                                            let st_auto = st_cf.clone();
                                                            v_flex()
                                                                .w(px(236.0))
                                                                .bg(pal_cf.bg_surface_elevated)
                                                                .p_1()
                                                                .gap_0p5()
                                                                .child(select_menu_row(
                                                                    "set-code-font-auto",
                                                                    None,
                                                                    tr(
                                                                        locale,
                                                                        "Auto (System Mono)",
                                                                        "自动（系统等宽字体）",
                                                                    ),
                                                                    None,
                                                                    is_auto,
                                                                    None,
                                                                    &pal_cf,
                                                                    move |window, cx| {
                                                                        st_auto.update(cx, |s, cx| {
                                                                            s.store.set_code_font_family(None);
                                                                            cx.notify();
                                                                        });
                                                                        pop_auto.update(cx, |p, cx| p.dismiss(window, cx));
                                                                    },
                                                                ))
                                                                .children(fonts_for_pop.iter().enumerate().map(|(i, &font_name)| {
                                                                    let pop_f = pop.clone();
                                                                    let st_f = st_cf.clone();
                                                                    let selected = current_mono.as_deref() == Some(font_name);
                                                                    select_menu_row(
                                                                        ElementId::Name(format!("set-code-font-{i}").into()),
                                                                        None,
                                                                        font_name,
                                                                        None,
                                                                        selected,
                                                                        Some(font_name),
                                                                        &pal_cf,
                                                                        move |window, cx| {
                                                                            st_f.update(cx, |s, cx| {
                                                                                s.store.set_code_font_family(Some(font_name.to_owned()));
                                                                                cx.notify();
                                                                            });
                                                                            pop_f.update(cx, |p, cx| p.dismiss(window, cx));
                                                                        },
                                                                    )
                                                                }))
                                                        }),
                                                ),
                                        )
                                        .child({
                                            let st_cdec = app_state.clone();
                                            let st_cinc = app_state.clone();
                                            let can_dec = current_code_size > CODE_FONT_SIZE_MIN + 0.01;
                                            let can_inc = current_code_size < CODE_FONT_SIZE_MAX - 0.01;
                                            h_flex()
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
                                                                .child(t(locale, UiText::SettingsCodeFontSizeLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(12.0))
                                                                .text_color(palette.text_muted)
                                                                .child(tr(
                                                                    locale,
                                                                    "Adjust monospace size for code blocks and diffs.",
                                                                    "调整代码块与差异视图的等宽字号。",
                                                                )),
                                                        ),
                                                )
                                                .child(numeric_stepper(
                                                    "set-code-size",
                                                    format!("{current_code_size:.0} px"),
                                                    can_dec,
                                                    can_inc,
                                                    palette,
                                                    move |_, cx| {
                                                        st_cdec.update(cx, |s, cx| {
                                                            let next = (s.store.config.clamped_code_font_size() - 1.0)
                                                                .round()
                                                                .clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX);
                                                            s.store.set_code_font_size(next);
                                                            cx.notify();
                                                        });
                                                    },
                                                    move |_, cx| {
                                                        st_cinc.update(cx, |s, cx| {
                                                            let next = (s.store.config.clamped_code_font_size() + 1.0)
                                                                .round()
                                                                .clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX);
                                                            s.store.set_code_font_size(next);
                                                            cx.notify();
                                                        });
                                                    },
                                                ))
                                        })
                                        .child(
                                            v_flex()
                                                .pt_3p5()
                                                .pb_1()
                                                .gap_2()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(palette.fs(13.0))
                                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                .text_color(palette.text_primary)
                                                                .child(t(locale, UiText::SettingsCodePreviewLabel)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(palette.fonts.micro)
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "{} · tm-themes v1.12.12 · MIT",
                                                                    palette.code_theme.id.display_name()
                                                                )),
                                                        ),
                                                )
                                                .child(render_treesitter_code_card(
                                                    app_state,
                                                    "settings-code-preview",
                                                    "rust",
                                                    SETTINGS_CODE_PREVIEW_SNIPPET,
                                                    &preview_highlighter,
                                                    palette,
                                                    locale,
                                                )),
                                        )
                                })
                                .child(
                                    settings_group_card(palette)
                                        .child(setting_toggle_row(
                                            t(locale, UiText::SettingsCompactRowsLabel),
                                            t(locale, UiText::SettingsCompactRowsDesc),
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
                                            t(locale, UiText::SettingsAutoCheckpointLabel),
                                            t(locale, UiText::SettingsAutoCheckpointDesc),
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
                                        ))
                                        .child(
                                            v_flex()
                                                .py_3p5()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(13.5))
                                                        .text_color(palette.text_primary)
                                                        .child(t(locale, UiText::SettingsAutoSaveLabel)),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(12.0))
                                                        .text_color(palette.text_muted)
                                                        .child(t(locale, UiText::SettingsAutoSaveDesc)),
                                                ),
                                        ),
                                )
                                .into_any_element()
                        }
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
                                            "存在 {blocking} 项阻塞问题，修复后才能正常执行对话回合（检测时间 {checked_at}）。"
                                        ),
                                        Locale::EnUs => format!(
                                            "{blocking} blocking issue(s) must be fixed before live chat turns can succeed (checked {checked_at})."
                                        ),
                                    }
                                } else if warnings > 0 {
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "0 项阻塞问题 · {warnings} 项需要注意 · {ready} 项就绪（检测时间 {checked_at}）。"
                                        ),
                                        Locale::EnUs => format!(
                                            "0 blocking issues · {warnings} item(s) need attention · {ready} ready (checked {checked_at})."
                                        ),
                                    }
                                } else {
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "实时对话与编码环境就绪 · {ready} 项就绪，{optional_missing} 项可选缺失（检测时间 {checked_at}）。"
                                        ),
                                        Locale::EnUs => format!(
                                            "Environment ready for live chat & coding · {ready} ready, {optional_missing} optional missing (checked {checked_at})."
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
                                                        tr(
                                                            locale,
                                                            "Environment & Self-Check",
                                                            "环境与自检",
                                                        ),
                                                        Some(tr(
                                                            locale,
                                                            "Honest live audit of runtime binaries, API keys / ACP agents, and CLI tools — with one-click repair.",
                                                            "真实检测运行时依赖、API 密钥 / ACP Agent 与 CLI 工具状态，并支持一键修复。",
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
                                                                    "Auto-Fix Safe Items",
                                                                    "一键修复安全项",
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
                                                    .child(metric_col(
                                                        tr(locale, "Blocking", "阻塞"),
                                                        &blocking.to_string(),
                                                        palette,
                                                    ))
                                                    .child(metric_col(
                                                        tr(locale, "Attention", "待关注"),
                                                        &warnings.to_string(),
                                                        palette,
                                                    ))
                                                    .child(metric_col(
                                                        tr(locale, "Ready", "就绪"),
                                                        &ready.to_string(),
                                                        palette,
                                                    ))
                                                    .child(metric_col(
                                                        tr(locale, "Optional missing", "可选缺失"),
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
                                                        .child(cat.label_for(locale)),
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
                                                                                .child(item.severity.label_for(locale)),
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
                            SettingsTab::Gateway => v_flex()
                                .gap_5()
                                .child(flat_section_heading(
                                    tr(locale, "Security & Approvals", "安全与审批"),
                                    Some(tr(
                                        locale,
                                        "M10 safety policies are enforced by the runtime and cannot be bypassed by UI actions.",
                                        "M10 安全策略由运行时强制执行，无法通过 UI 操作绕过。",
                                    )),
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
                                .into_any_element(),
                            SettingsTab::Models => {
                                let proxy_summary = match &live_status {
                                    Some(st) => match st.system_proxy.state {
                                        qioqio_contract::api::HealthState::Ok => tr(
                                            locale,
                                            "System proxy takeover is active.",
                                            "系统代理接管当前处于开启状态。",
                                        ),
                                        qioqio_contract::api::HealthState::Disabled => tr(
                                            locale,
                                            "Optional system proxy takeover is not enabled (normal for direct workspace use).",
                                            "可选系统代理接管未启用（直连工作区模式下的正常状态）。",
                                        ),
                                        _ => tr(
                                            locale,
                                            "System proxy requires attention. Use Restore System Proxy to revert cleanly.",
                                            "系统代理状态异常，请点击“恢复系统代理”以安全回滚。",
                                        ),
                                    },
                                    None => tr(
                                        locale,
                                        "qioqiod is not connected. Start the local background service to manage network routing.",
                                        "qioqiod 未连接。请启动本地后台服务以管理网络路由。",
                                    ),
                                };
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        tr(locale, "Network & Service", "网络与服务"),
                                        Some(tr(
                                            locale,
                                            "Actions here affect OS-level proxy settings and require explicit confirmation.",
                                            "此处的配置会影响操作系统级代理设置，需经显式确认后生效。",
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
                                                        .on_click(move |_, _, cx| {
                                                            st_retake.update(cx, |s, cx| {
                                                                s.run_gateway_proxy_action(false, cx);
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "set-net-offline-recovery",
                                                            t(locale, UiText::SettingsOfflineRestore),
                                                            ControlTone::Ghost,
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
                                                    )
                                                    .child(
                                                        action_button(
                                                            "set-net-start-qioqiod",
                                                            tr(
                                                                locale,
                                                                "Start / Connect qioqiod",
                                                                "启动 / 连接 qioqiod",
                                                            ),
                                                            ControlTone::Ghost,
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
                                                            .child(tr(
                                                                locale,
                                                                "Local Gateway Root CA",
                                                                "本地网关根证书 (CA)",
                                                            )),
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
                                                                match locale {
                                                                    Locale::ZhCn => format!(
                                                                        "已初始化 · {ca_path_str}"
                                                                    ),
                                                                    Locale::EnUs => format!(
                                                                        "Initialized · {ca_path_str}"
                                                                    ),
                                                                }
                                                            } else {
                                                                match locale {
                                                                    Locale::ZhCn => format!(
                                                                        "未初始化 · 预期路径 {ca_path_str}"
                                                                    ),
                                                                    Locale::EnUs => format!(
                                                                        "Not initialized · Expected at {ca_path_str}"
                                                                    ),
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
                                                    .child(
                                                        action_button(
                                                            "set-net-ca-copy",
                                                            tr(
                                                                locale,
                                                                "Copy CA Path",
                                                                "复制证书路径",
                                                            ),
                                                            ControlTone::Ghost,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        ca_path_copy.clone(),
                                                                    ),
                                                                );
                                                                st_ca_copy.update(cx, |s, cx| {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Info,
                                                                        tr(
                                                                            locale,
                                                                            "CA path copied",
                                                                            "已复制 CA 证书路径",
                                                                        ),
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
                                                            .child(tr(
                                                                locale,
                                                                "Remote Daemon Pairing (WebSocket / SSH Tunnel)",
                                                                "远程守护进程配对（WebSocket / SSH 隧道）",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(12.0))
                                                            .text_color(palette.text_muted)
                                                            .child(tr(
                                                                locale,
                                                                "Attach to a remote `qioqio-harness daemon --ws` endpoint. Saved targets store URLs only; session tokens stay in memory.",
                                                                "连接远程 `qioqio-harness daemon --ws` 端点。已保存的目标仅保存 URL，会话令牌仅保留在内存中。",
                                                            )),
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
                                                        action_button(
                                                            "set-net-ws-connect",
                                                            tr(locale, "Connect", "连接"),
                                                            ControlTone::Primary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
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
                                                                            tr(
                                                                                locale,
                                                                                "Saved remote daemon target",
                                                                                "已保存远程守护进程目标",
                                                                            ),
                                                                            Some(
                                                                                tr(
                                                                                    locale,
                                                                                    "URL saved without plaintext token",
                                                                                    "仅保存了 URL，未持久化明文令牌",
                                                                                )
                                                                                .into(),
                                                                            ),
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
                                    .into_any_element()
                            }
                            SettingsTab::GitWorktrees => {
                                let st_adaptive = app_state.clone();
                                v_flex()
                                    .gap_5()
                                    .child(flat_section_heading(
                                        tr(locale, "Workspace & Git", "工作区与 Git"),
                                        Some(tr(
                                            locale,
                                            "Defaults used when creating new threads, isolated Git worktrees, and M6 adaptive Harness routing.",
                                            "新建对话、创建隔离 Git worktree 与启用 M6 自适应 Harness 路由时的默认配置。",
                                        )),
                                        palette,
                                    ))
                                    .child(
                                        v_flex()
                                            .border_t_1()
                                            .border_color(palette.border_subtle)
                                            .child(flat_info_row(
                                                tr(locale, "Default model", "默认模型"),
                                                &cfg.default_model_id,
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                tr(
                                                    locale,
                                                    "Default reasoning effort",
                                                    "默认推理深度",
                                                ),
                                                cfg.default_reasoning_effort.label_for(locale),
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                tr(locale, "Default work mode", "默认执行模式"),
                                                cfg.default_work_mode.label_for(locale),
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                tr(
                                                    locale,
                                                    "Worktree branch prefix",
                                                    "Worktree 分支前缀",
                                                ),
                                                &cfg.worktree_prefix,
                                                palette,
                                            ))
                                            .child(setting_toggle_row(
                                                tr(
                                                    locale,
                                                    "Adaptive Harness routing (M6)",
                                                    "自适应 Harness 路由 (M6)",
                                                ),
                                                tr(
                                                    locale,
                                                    "Defers heavy hook plugins on lightweight read-only prompts while keeping security guards and KV-cache prefixes intact.",
                                                    "在轻量只读提示词下延后加载重型钩子插件，同时完整保留安全校验与 KV 缓存前缀。",
                                                ),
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
                                    .child({
                                        let st_proj_add = app_state.clone();
                                        let can_remove_any = projects_snapshot.len() > 1;
                                        v_flex()
                                            .gap_3()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(flat_section_heading(
                                                        tr(locale, "Workspace Projects", "工作区项目"),
                                                        Some(tr(
                                                            locale,
                                                            "Projects shown in the sidebar project filter and thread creation menu.",
                                                            "用于侧边栏项目筛选器与新建对话的工作区目录。",
                                                        )),
                                                        palette,
                                                    ))
                                                    .child(
                                                        action_button(
                                                            "set-proj-add",
                                                            t(locale, UiText::SidebarAddProject),
                                                            ControlTone::Secondary,
                                                            ControlSize::Default,
                                                            palette,
                                                        )
                                                        .icon(Icon::new(LucideIcon::FolderPlus))
                                                        .on_click(move |_, _, cx| {
                                                                st_proj_add.update(cx, |s, cx| {
                                                                    s.store.command_palette_open = true;
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                settings_group_card(palette).children(
                                                    projects_snapshot.iter().enumerate().map(|(idx, proj)| {
                                                        let pid = proj.id.clone();
                                                        let thread_count = threads_snapshot
                                                            .iter()
                                                            .filter(|t| t.project_id == proj.id)
                                                            .count();
                                                        let is_last = idx + 1 == projects_snapshot.len();
                                                        let st_rm = app_state.clone();
                                                        h_flex()
                                                            .w_full()
                                                            .min_w_0()
                                                            .py_3()
                                                            .gap_3()
                                                            .items_center()
                                                            .when(!is_last, |r| {
                                                                r.border_b_1().border_color(palette.border_subtle)
                                                            })
                                                            .child(
                                                                Icon::new(LucideIcon::Folder)
                                                                    .size(palette.icon(15.0))
                                                                    .text_color(palette.text_secondary),
                                                            )
                                                            .child(
                                                                v_flex()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .gap_0p5()
                                                                    .child(
                                                                        div()
                                                                            .truncate()
                                                                            .text_size(palette.fs(13.5))
                                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                                            .text_color(palette.text_primary)
                                                                            .child(proj.name.clone()),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .truncate()
                                                                            .text_size(palette.fs(12.0))
                                                                            .text_color(palette.text_muted)
                                                                            .child(format!(
                                                                                "{} · {} {}",
                                                                                proj.root_path,
                                                                                thread_count,
                                                                                tr(locale, "threads", "个对话")
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                action_button(
                                                                    ElementId::Name(
                                                                        format!("set-proj-rm-{}", proj.id).into(),
                                                                    ),
                                                                    tr(locale, "Remove", "移除"),
                                                                    ControlTone::Ghost,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .disabled(!can_remove_any)
                                                                .on_click(move |_, _, cx| {
                                                                    let id_rm = pid.clone();
                                                                    st_rm.update(cx, |s, cx| {
                                                                        if let Err(err) = s.store.remove_project(&id_rm) {
                                                                            s.store.push_toast(
                                                                                ToastLevel::Warning,
                                                                                err,
                                                                                None,
                                                                            );
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            )
                                                    }),
                                                ),
                                            )
                                    })
                                    .into_any_element()
                            }
                            SettingsTab::StorageToml => v_flex()
                                .gap_6()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(flat_section_heading(
                                            tr(
                                                locale,
                                                "Diagnostics & Advanced",
                                                "诊断与高级设置",
                                            ),
                                            Some(tr(
                                                locale,
                                                "Live self-checks, internal service endpoints, local storage paths, and developer tools.",
                                                "实时系统自检、内部服务端点、本地存储路径与开发者调试工具。",
                                            )),
                                            palette,
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .child({
                                                    let st_doc = app_state.clone();
                                                    action_button(
                                                        "set-diag-doctor",
                                                        tr(
                                                            locale,
                                                            "Run Harness Doctor",
                                                            "运行 Harness 体检",
                                                        ),
                                                        ControlTone::Secondary,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        st_doc.update(cx, |s, cx| {
                                                            s.run_harness_doctor(cx);
                                                        });
                                                    })
                                                })
                                                .child(
                                                    action_button(
                                                        "set-diag-run",
                                                        if diag_running {
                                                            tr(locale, "Running…", "检测中…")
                                                        } else {
                                                            tr(
                                                                locale,
                                                                "Run Gateway Checks",
                                                                "运行网关检查",
                                                            )
                                                        },
                                                        ControlTone::Secondary,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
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
                                                tr(locale, "Auth Authority", "认证授权源"),
                                                &match locale {
                                                    Locale::ZhCn => format!(
                                                        "{}（{} 个网关供应商）",
                                                        doc.auth_authority, doc.registered_providers
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{} ({} gateway providers)",
                                                        doc.auth_authority, doc.registered_providers
                                                    ),
                                                },
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                tr(locale, "qioqiod Daemon", "qioqiod 守护进程"),
                                                &match locale {
                                                    Locale::ZhCn => format!(
                                                        "{} · {} 个托管会话",
                                                        doc.daemon_status, doc.hosted_session_count
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{} · {} hosted sessions",
                                                        doc.daemon_status, doc.hosted_session_count
                                                    ),
                                                },
                                                palette,
                                            ))
                                            .child(flat_info_row(
                                                tr(locale, "ACP Adapters", "ACP 适配器"),
                                                &match locale {
                                                    Locale::ZhCn => format!(
                                                        "{}/{} 已就绪 ({})",
                                                        doc.acp_ready_count,
                                                        doc.acp_total_count,
                                                        doc.acp_summary
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{}/{} on PATH ({})",
                                                        doc.acp_ready_count,
                                                        doc.acp_total_count,
                                                        doc.acp_summary
                                                    ),
                                                },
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
                                                        .child(match locale {
                                                            Locale::ZhCn => format!(
                                                                "当前对话事件树（{} 条事件）",
                                                                events.len()
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "Active Thread Event Tree ({} events)",
                                                                events.len()
                                                            ),
                                                        }),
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
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!("ev-rewind-{}", ev.event_id).into(),
                                                                ),
                                                                tr(
                                                                    locale,
                                                                    "Rewind here",
                                                                    "回退至此",
                                                                ),
                                                                ControlTone::Ghost,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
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
                                                            .child(if chk.ok {
                                                                tr(locale, "OK", "正常")
                                                            } else {
                                                                tr(locale, "Check", "需检查")
                                                            }),
                                                    )
                                            })),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .border_t_1()
                                        .border_color(palette.border_subtle)
                                        .child(flat_info_row(
                                            tr(locale, "Service internals", "服务内部状态"),
                                            &match &live_status {
                                                Some(st) => match locale {
                                                    Locale::ZhCn => format!(
                                                        "阶段: {:?} · 网关 :{} · 前端 :{} · 代理: {:?}",
                                                        st.phase,
                                                        st.gateway.port,
                                                        st.frontend.port,
                                                        st.system_proxy.state
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "Phase: {:?} · Gateway :{} · Frontend :{} · Proxy: {:?}",
                                                        st.phase,
                                                        st.gateway.port,
                                                        st.frontend.port,
                                                        st.system_proxy.state
                                                    ),
                                                },
                                                None => tr(locale, "Disconnected", "未连接")
                                                    .to_owned(),
                                            },
                                            palette,
                                        ))
                                        .child(flat_info_row(
                                            tr(locale, "Preferences TOML", "TOML 配置文件"),
                                            &config_path_str,
                                            palette,
                                        ))
                                        .child(flat_info_row(
                                            tr(locale, "Local SQLite WAL", "本地 SQLite WAL"),
                                            db_label,
                                            palette,
                                        ))
                                        .child(setting_toggle_row(
                                            tr(
                                                locale,
                                                "Show Developer Panel controls",
                                                "显示开发者面板入口",
                                            ),
                                            tr(
                                                locale,
                                                "Expose mock transport and preset inspector buttons in Workspace chrome (Ctrl+Shift+D).",
                                                "在工作区界面中展示模拟传输与预设调试工具（快捷键 Ctrl+Shift+D）。",
                                            ),
                                            "set-view-devtools",
                                            cfg.show_developer_tools,
                                            palette,
                                            move |v, cx| {
                                                st_dev_tools.update(cx, |s, cx| {
                                                    s.store.set_show_developer_tools(v);
                                                    cx.notify();
                                                });
                                            },
                                        ))
                                        .child({
                                            let st_reset = app_state.clone();
                                            h_flex()
                                                .py_3p5()
                                                .justify_between()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            locale,
                                                            "TOML Preferences",
                                                            "TOML 偏好配置",
                                                        )),
                                                )
                                                .child(
                                                    action_button(
                                                        "set-reset-config-btn",
                                                        t(locale, UiText::SettingsResetConfig),
                                                        ControlTone::Ghost,
                                                        ControlSize::Default,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                            st_reset.update(cx, |s, cx| {
                                                                s.store.delete_confirm_modal =
                                                                    Some(DeleteConfirmTarget::ResetConfig);
                                                                cx.notify();
                                                            });
                                                        }),
                                                )
                                        }),
                                )
                                .into_any_element(),
                        }),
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
        .flex_1()
        .min_w_0()
        .p_3p5()
        .gap_1()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .truncate()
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

#[allow(clippy::too_many_arguments)]
fn theme_option(
    id_slug: &str,
    title: &str,
    bg_canvas: gpui_kit::Hsla,
    bg_side: gpui_kit::Hsla,
    fg_accent: gpui_kit::Hsla,
    border_col: gpui_kit::Hsla,
    selected: bool,
    palette: &T3Palette,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    v_flex()
        .id(ElementId::Name(format!("set-theme-{id_slug}").into()))
        .flex_1()
        .min_w_0()
        .cursor_pointer()
        .p_2p5()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .on_click(move |_, _, cx| on_click(cx))
        .child(
            // Mini UI wireframe preview (30% sidebar + 70% centered welcome composer)
            h_flex()
                .w_full()
                .h(px(74.0))
                .rounded_md()
                .overflow_hidden()
                .bg(bg_canvas)
                .border_1()
                .border_color(border_col)
                .child(
                    v_flex()
                        .w(gpui_kit::relative(0.30))
                        .h_full()
                        .p_2()
                        .gap_1p5()
                        .bg(bg_side)
                        .child(div().w_full().h(px(3.0)).rounded_full().bg(fg_accent.opacity(0.35)))
                        .child(div().w(gpui_kit::relative(0.82)).h(px(3.0)).rounded_full().bg(fg_accent.opacity(0.25)))
                        .child(div().w(gpui_kit::relative(0.68)).h(px(3.0)).rounded_full().bg(fg_accent.opacity(0.2))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(div().w(gpui_kit::relative(0.52)).h(px(4.0)).rounded_full().bg(fg_accent.opacity(0.5)))
                        .child(
                            div()
                                .w(gpui_kit::relative(0.76))
                                .h(px(22.0))
                                .rounded_md()
                                .border_1()
                                .border_color(fg_accent.opacity(0.35)),
                        ),
                ),
        )
        .child(
            h_flex()
                .px_0p5()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                )
                .when(selected, |r| {
                    r.child(
                        Icon::new(LucideIcon::Check)
                            .size(palette.icon(13.5))
                            .text_color(palette.accent),
                    )
                }),
        )
        .test_support()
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
