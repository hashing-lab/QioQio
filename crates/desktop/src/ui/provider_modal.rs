use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::ToastLevel;
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::env_check::{DetectedCredentialKind, DetectedLocalCredential};
use crate::infra::http_client::{CreateGatewayProviderRequest, UpdateGatewayProviderRequest};
use crate::state::{AppState, DeleteConfirmTarget, ProviderModalTab};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
};
use crate::ui::motion;

/// Mandatory hover tooltip for all vendor-prohibited / abuse-blocked proxy entries.
pub const ANTI_ABUSE_TOOLTIP: &str = "QioQio 不支持滥用";

pub struct ProviderTemplate {
    pub label: &'static str,
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    pub protocol: &'static str,
    pub default_test_model: &'static str,
    pub local: bool,
    pub abuse_blocked: bool,
}

/// Returns a sensible low-cost default model ID for `ping`/`pong` connectivity checks.
#[must_use]
pub fn default_test_model_for_provider(id: &str, protocol: &str, base_url: &str) -> &'static str {
    let hint = format!("{id} {base_url}").to_ascii_lowercase();
    if hint.contains("bigmodel") || hint.contains("zhipu") || hint.contains("glm") {
        return "glm-4.7";
    }
    if hint.contains("deepseek") {
        return "deepseek-chat";
    }
    if hint.contains("openrouter") {
        return "openai/gpt-4o-mini";
    }
    if hint.contains("moonshot") || hint.contains("kimi") {
        return "moonshot-v1-8k";
    }
    if hint.contains("minimax") {
        return "MiniMax-Text-01";
    }
    if hint.contains("127.0.0.1") || hint.contains("localhost") || hint.contains("ollama") {
        return "";
    }
    match protocol.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "claude-haiku-4-5",
        "gemini" => "gemini-2.5-flash",
        _ if hint.contains("gemini") || hint.contains("googleapis") => "gemini-2.5-flash",
        _ if hint.contains("openai") => "gpt-4o-mini",
        _ => "",
    }
}

impl ProviderTemplate {
    pub fn label_for(&self, locale: Locale) -> &'static str {
        match (self.id, locale) {
            ("custom-provider", Locale::ZhCn) => "自定义",
            ("antigravity-reverse-proxy", Locale::ZhCn) => "Antigravity（反代）",
            _ => self.label,
        }
    }
}

pub const PROVIDER_TEMPLATES: &[ProviderTemplate] = &[
    ProviderTemplate {
        label: "Anthropic",
        id: "anthropic",
        name: "Anthropic",
        base_url: "https://api.anthropic.com",
        protocol: "anthropic",
        default_test_model: "claude-haiku-4-5",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "OpenAI",
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        protocol: "openai-compat",
        default_test_model: "gpt-4o-mini",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "DeepSeek",
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        protocol: "openai-compat",
        default_test_model: "deepseek-chat",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Gemini",
        id: "google-gemini",
        name: "Google Gemini",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        protocol: "openai-compat",
        default_test_model: "gemini-2.5-flash",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "BigModel",
        id: "bigmodel-glm",
        name: "BigModel (GLM Official)",
        base_url: "https://open.bigmodel.cn/api/coding/paas/v4",
        protocol: "openai-compat",
        default_test_model: "glm-4.7",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "OpenRouter",
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        protocol: "openai-compat",
        default_test_model: "openai/gpt-4o-mini",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Moonshot",
        id: "moonshot",
        name: "Moonshot (Kimi)",
        base_url: "https://api.moonshot.cn/v1",
        protocol: "openai-compat",
        default_test_model: "moonshot-v1-8k",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "MiniMax",
        id: "minimax",
        name: "MiniMax",
        base_url: "https://api.minimax.chat/v1",
        protocol: "openai-compat",
        default_test_model: "MiniMax-Text-01",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Ollama",
        id: "local-ollama",
        name: "Local Ollama",
        base_url: "http://127.0.0.1:11434/v1",
        protocol: "openai-compat",
        default_test_model: "",
        local: true,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Custom",
        id: "custom-provider",
        name: "Custom Provider",
        base_url: "https://api.example.com/v1",
        protocol: "openai-compat",
        default_test_model: "",
        local: false,
        abuse_blocked: false,
    },
    ProviderTemplate {
        label: "Antigravity (Proxy)",
        id: "antigravity-reverse-proxy",
        name: "Antigravity Reverse Proxy",
        base_url: "",
        protocol: "blocked",
        default_test_model: "",
        local: false,
        abuse_blocked: true,
    },
];

pub struct BlockedAbuseChannel {
    pub id: &'static str,
    pub title: &'static str,
    pub official_reason: &'static str,
    pub official_reason_en: &'static str,
}

impl BlockedAbuseChannel {
    #[must_use]
    pub fn official_reason_for(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::ZhCn => self.official_reason,
            Locale::EnUs => self.official_reason_en,
        }
    }
}

/// Hard anti-abuse redline (AGENTS.md): applies strictly to Antigravity only.
pub const BLOCKED_ABUSE_CHANNELS: &[BlockedAbuseChannel] = &[BlockedAbuseChannel {
    id: "antigravity-reverse-proxy",
    title: "Antigravity (Reverse Proxy)",
    official_reason: "官方明确禁止反代 Antigravity 私有端点或复用本地 OAuth Token；合规接入请使用 设置 → 扩展 → 智能体 中的 Antigravity ACP",
    official_reason_en: "Reverse-proxying Antigravity endpoints or reusing local OAuth tokens is prohibited. Use the official Antigravity ACP adapter under Settings → Extensions → Agents.",
}];

pub fn slugify_provider_id(name: &str, fallback: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let cleaned = slug.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Centered Add / Edit Provider + OAuth Wizard Modal (`w(px(560.0))`).
#[allow(clippy::too_many_arguments)]
pub fn render_provider_modal(
    app_state: &Entity<AppState>,
    provider_name: &Entity<InputState>,
    provider_url: &Entity<InputState>,
    add_provider_key: &Entity<InputState>,
    provider_test_model: &Entity<InputState>,
    oauth_code: &Entity<InputState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_tab = store.provider_modal_tab;
    let editing_id = store.editing_provider_id.clone();
    let is_editing = editing_id.is_some();
    let tpl_idx = store
        .add_provider_template
        .min(PROVIDER_TEMPLATES.len().saturating_sub(1));
    let add_protocol = store.add_provider_protocol.clone();
    let add_error = store.add_provider_error.clone();
    let submitting = store.add_provider_submitting;
    let testing = store.provider_modal_testing;
    let test_result = store.provider_modal_test_result.clone();
    let pending_oauth = store.pending_oauth_flow.clone();
    let existing_provider_ids: HashSet<String> =
        store.live_providers.iter().map(|p| p.id.clone()).collect();

    let st_bg = app_state.clone();
    let st_close_x = app_state.clone();
    let st_cancel = app_state.clone();
    let st_submit = app_state.clone();
    let st_test = app_state.clone();

    let modal_title = if is_editing {
        t(locale, UiText::ModalEditProvider)
    } else {
        t(locale, UiText::ProvidersAddProvider)
    };

    let tab_active_bg = palette.segmented_active_bg();
    let tab_active_border = palette.segmented_active_border();

    let tab_btn = |tab: ProviderModalTab, label: &'static str, id: &'static str| {
        let selected = active_tab == tab;
        let st = app_state.clone();
        let n_in = provider_name.clone();
        let u_in = provider_url.clone();
        h_flex()
            .id(id)
            .flex_1()
            .cursor_pointer()
            .h(px(28.0))
            .rounded_md()
            .items_center()
            .justify_center()
            .bg(if selected {
                tab_active_bg
            } else {
                gpui_kit::transparent_black()
            })
            .when(selected, |el| el.border_1().border_color(tab_active_border))
            .hover(|s| {
                if selected {
                    s
                } else {
                    s.bg(palette.action_hover())
                }
            })
            .on_click(move |_, window, cx| {
                if tab == ProviderModalTab::LocalServer {
                    n_in.update(cx, |i, cx| i.set_value("Local Ollama", window, cx));
                    u_in.update(cx, |i, cx| {
                        i.set_value("http://127.0.0.1:11434/v1", window, cx);
                    });
                }
                st.update(cx, |s, cx| {
                    s.store.provider_modal_tab = tab;
                    s.store.add_provider_error = None;
                    s.store.provider_modal_test_result = None;
                    if tab == ProviderModalTab::LocalServer {
                        s.store.add_provider_protocol = "openai-compat".to_owned();
                    }
                    cx.notify();
                });
            })
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .font_weight(if selected {
                        gpui_kit::FontWeight::SEMIBOLD
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    })
                    .child(label),
            )
            .test_support()
    };

    let tpl = &PROVIDER_TEMPLATES[tpl_idx];
    let is_local_tab = active_tab == ProviderModalTab::LocalServer || tpl.local;
    let fallback_id = tpl.id.to_owned();
    let fallback_name = if active_tab == ProviderModalTab::LocalServer {
        "Local Ollama".to_owned()
    } else {
        tpl.name.to_owned()
    };
    let fallback_url = if active_tab == ProviderModalTab::LocalServer {
        "http://127.0.0.1:11434/v1".to_owned()
    } else {
        tpl.base_url.to_owned()
    };
    let fallback_test_model = if active_tab == ProviderModalTab::LocalServer {
        String::new()
    } else {
        tpl.default_test_model.to_owned()
    };
    let current_proto = if add_protocol.trim().is_empty() {
        tpl.protocol.to_owned()
    } else {
        add_protocol
    };

    let url_for_test = provider_url.clone();
    let key_for_test = add_provider_key.clone();
    let model_for_test = provider_test_model.clone();
    let fallback_url_for_test = fallback_url.clone();
    let fallback_model_for_test = fallback_test_model.clone();
    let proto_for_test = current_proto.clone();
    let edit_id_for_test = editing_id.clone();

    let name_for_sub = provider_name.clone();
    let url_for_sub = provider_url.clone();
    let key_for_sub = add_provider_key.clone();
    let edit_id_for_sub = editing_id;
    let submit_proto = current_proto.clone();

    motion::animate_modal_backdrop(
        div()
            .id("add-prov-backdrop")
            .absolute()
            .inset_0()
            .bg(palette.modal_scrim())
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.add_provider_open = false;
                    s.store.editing_provider_id = None;
                    s.store.add_provider_error = None;
                    s.store.provider_modal_test_result = None;
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("add-prov-panel")
                    .w(px(560.0))
                    .max_h(px(680.0))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // Modal Header
                    .child(
                        h_flex()
                            .px_5()
                            .py_3p5()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.fonts.lg)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(modal_title),
                            )
                            .child(
                                icon_button(
                                    "add-prov-close-x",
                                    LucideIcon::X,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_close_x.update(cx, |s, cx| {
                                        s.store.add_provider_open = false;
                                        s.store.editing_provider_id = None;
                                        s.store.add_provider_error = None;
                                        s.store.provider_modal_test_result = None;
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    // Segmented Tab Switcher (API Key | Local Server | OAuth Login)
                    .when(!is_editing, |card| {
                        card.child(
                            h_flex()
                                .mx_5()
                                .mt_3()
                                .p_0p5()
                                .gap_1()
                                .rounded_lg()
                                .bg(palette.bg_row_hover)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(tab_btn(
                                    ProviderModalTab::ApiKey,
                                    t(locale, UiText::ModalTabApiKey),
                                    "add-prov-tab-apikey",
                                ))
                                .child(tab_btn(
                                    ProviderModalTab::LocalServer,
                                    t(locale, UiText::ModalTabLocalServer),
                                    "add-prov-tab-local",
                                ))
                                .child(tab_btn(
                                    ProviderModalTab::OAuth,
                                    t(locale, UiText::ModalTabOAuth),
                                    "add-prov-tab-oauth",
                                )),
                        )
                    })
                    // Scrollable Body
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .px_5()
                            .py_4()
                            .gap_3p5()
                            .overflow_y_scrollbar()
                            .id("add-prov-modal-scroll")
                            // Tab 1 & Edit Mode: Brand Template Grid + Name + URL + Protocol + API Key
                            .when(active_tab == ProviderModalTab::ApiKey || is_editing, |body| {
                                let protocols: &[(&str, &str)] = &[
                                    ("openai-compat", tr(locale, "OpenAI Compat", "OpenAI 兼容")),
                                    ("anthropic", "Anthropic"),
                                    ("gemini", "Gemini"),
                                ];
                                body.when(!is_editing, |col| {
                                    col.child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .children(
                                                PROVIDER_TEMPLATES
                                                    .iter()
                                                    .enumerate()
                                                    .filter(|(_, item)| !item.local)
                                                    .map(
                                                |(idx, tpl_item)| {
                                                    let tpl_brand = BrandIcon::for_provider_or_model(
                                                        &format!(
                                                            "{} {}",
                                                            tpl_item.id, tpl_item.label
                                                        ),
                                                    );
                                                    if tpl_item.abuse_blocked {
                                                        return crate::ui::controls::control_button(ElementId::Name(
                                                            format!("add-prov-tpl-{}", tpl_item.id)
                                                                .into(),
                                                        ), crate::ui::controls::ControlTone::Ghost, crate::ui::controls::ControlSize::Compact, palette)
                                                        .with_size(gpui_kit::component::Size::Small)
                                                        .disabled(true)
                                                        .cursor_not_allowed()
                                                        .opacity(0.45)
                                                        .h_auto()
                                                        .px_2p5()
                                                        .py_1()
                                                        .rounded_md()
                                                        .border_1()
                                                        .border_color(palette.border_subtle)
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_muted)
                                                        .tooltip(ANTI_ABUSE_TOOLTIP)
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(render_brand_icon(
                                                                    tpl_brand,
                                                                    palette.icon(13.0),
                                                                    palette,
                                                                ))
                                                                .child(tpl_item.label_for(locale)),
                                                        )
                                                        .into_any_element();
                                                    }
                                                    let active = idx == tpl_idx;
                                                    let already_cfg =
                                                        existing_provider_ids.contains(tpl_item.id);
                                                    let st_t = app_state.clone();
                                                    let n_in = provider_name.clone();
                                                    let u_in = provider_url.clone();
                                                    let m_in = provider_test_model.clone();
                                                    let t_name = tpl_item.name;
                                                    let t_url = tpl_item.base_url;
                                                    let t_proto = tpl_item.protocol;
                                                    let t_model = tpl_item.default_test_model;
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("add-prov-tpl-{}", tpl_item.id)
                                                                .into(),
                                                        ))
                                                        .items_center()
                                                        .gap_1p5()
                                                        .cursor_pointer()
                                                        .px_2p5()
                                                        .py_1p5()
                                                        .rounded_lg()
                                                        .border_1()
                                                        .border_color(if active {
                                                            palette.accent
                                                        } else {
                                                            palette.border_subtle
                                                        })
                                                        .bg(if active {
                                                            palette.bg_row_active
                                                        } else {
                                                            palette.bg_sidebar
                                                        })
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(if active {
                                                            gpui_kit::FontWeight::SEMIBOLD
                                                        } else {
                                                            gpui_kit::FontWeight::MEDIUM
                                                        })
                                                        .text_color(if active {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_secondary
                                                        })
                                                        .hover(|s| s.bg(palette.bg_row_hover))
                                                        .on_click(move |_, window, cx| {
                                                            n_in.update(cx, |i, cx| {
                                                                i.set_value(t_name, window, cx);
                                                            });
                                                            u_in.update(cx, |i, cx| {
                                                                i.set_value(t_url, window, cx);
                                                            });
                                                            m_in.update(cx, |i, cx| {
                                                                i.set_value(t_model, window, cx);
                                                            });
                                                            st_t.update(cx, |s, cx| {
                                                                s.store.add_provider_template = idx;
                                                                s.store.add_provider_protocol =
                                                                    t_proto.to_owned();
                                                                s.store.add_provider_error = None;
                                                                s.store.provider_modal_test_result =
                                                                    None;
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(render_brand_icon(
                                                            tpl_brand,
                                                            palette.icon(13.0),
                                                            palette,
                                                        ))
                                                        .child(tpl_item.label_for(locale))
                                                        .when(already_cfg, |chip| {
                                                            chip.child(
                                                                div()
                                                                    .text_size(palette.fonts.micro)
                                                                    .text_color(palette.text_muted)
                                                                    .child(tr(
                                                                        locale,
                                                                        "· Added",
                                                                        "· 已配置",
                                                                    )),
                                                            )
                                                        })
                                                        .test_support()
                                                        .into_any_element()
                                                },
                                            )),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(t(locale, UiText::ProvidersDisplayName)),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_name).small(),
                                                provider_name,
                                                app_state,
                                            ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(t(locale, UiText::ProvidersBaseUrl)),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_url).small(),
                                                provider_url,
                                                app_state,
                                            ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(t(locale, UiText::ProvidersProtocol)),
                                        )
                                        .child({
                                            let selected_idx = protocols
                                                .iter()
                                                .position(|(pv, _)| *pv == current_proto)
                                                .unwrap_or(0);
                                            let st_p = app_state.clone();
                                            let proto_vals: Vec<&'static str> =
                                                protocols.iter().map(|(pv, _)| *pv).collect();
                                            h_flex().items_center().child(segmented_control(
                                                "add-prov-proto-seg",
                                                protocols
                                                    .iter()
                                                    .map(|(proto_val, proto_lbl)| SegmentedOption {
                                                        id: ElementId::Name(
                                                            format!("add-prov-proto-{proto_val}")
                                                                .into(),
                                                        ),
                                                        label: (*proto_lbl).into(),
                                                        icon: None,
                                                    })
                                                    .collect(),
                                                selected_idx,
                                                ControlSize::Compact,
                                                palette,
                                                move |idx, _, cx| {
                                                    if let Some(&pv) = proto_vals.get(idx) {
                                                        st_p.update(cx, |s, cx| {
                                                            s.store.add_provider_protocol =
                                                                pv.to_owned();
                                                            cx.notify();
                                                        });
                                                    }
                                                },
                                            ))
                                        }),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(if is_local_tab {
                                                    t(locale, UiText::ProvidersApiKeyOptional)
                                                } else {
                                                    t(locale, UiText::ProvidersApiKeyKeychain)
                                                }),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(add_provider_key).small().mask_toggle(),
                                                add_provider_key,
                                                app_state,
                                            ),
                                        )
                                        .when(is_editing, |hint| {
                                            hint.child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(t(locale, UiText::ModalKeyKeepHint)),
                                            )
                                        }),
                                )
                                .child(
                                    v_flex()
                                        .id("add-prov-test-model-field")
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(
                                                    locale,
                                                    "Test Model (optional)",
                                                    "测试模型（可选）",
                                                )),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_test_model).small(),
                                                provider_test_model,
                                                app_state,
                                            ),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    locale,
                                                    "Test Connection sends a minimal inference request (uses tiny quota) to verify credentials and latency.",
                                                    "点击「测试连接」将发送一次极简推理请求（消耗极少额度）以验证凭据与延迟。",
                                                )),
                                        )
                                        .test_support(),
                                )
                            })
                            // Tab 2: Local Server Presets (Ollama / LM Studio / vLLM)
                            .when(!is_editing && active_tab == ProviderModalTab::LocalServer, |body| {
                                let local_presets = [
                                    ("local-ollama", "Ollama", "http://127.0.0.1:11434/v1"),
                                    ("local-lmstudio", "LM Studio", "http://127.0.0.1:1234/v1"),
                                    (
                                        "local-vllm",
                                        tr(locale, "vLLM Local", "本地 vLLM"),
                                        "http://127.0.0.1:8000/v1",
                                    ),
                                ];
                                body.child(
                                    h_flex().gap_2().flex_wrap().children(
                                        local_presets.into_iter().map(|(pid, label, url)| {
                                            let n_in = provider_name.clone();
                                            let u_in = provider_url.clone();
                                            let m_in = provider_test_model.clone();
                                            let st_l = app_state.clone();
                                            action_button(
                                                ElementId::Name(
                                                    format!("add-prov-local-{pid}").into(),
                                                ),
                                                format!("{label} · {url}"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                n_in.update(cx, |i, cx| i.set_value(label, window, cx));
                                                u_in.update(cx, |i, cx| i.set_value(url, window, cx));
                                                m_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                st_l.update(cx, |s, cx| {
                                                    s.store.add_provider_protocol =
                                                        "openai-compat".to_owned();
                                                    s.store.provider_modal_test_result = None;
                                                    cx.notify();
                                                });
                                            })
                                        }),
                                    ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(t(locale, UiText::ProvidersDisplayName)),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_name).small(),
                                                provider_name,
                                                app_state,
                                            ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(t(locale, UiText::ProvidersBaseUrl)),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_url).small(),
                                                provider_url,
                                                app_state,
                                            ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .id("add-prov-test-model-field")
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(
                                                    locale,
                                                    "Test Model (optional — auto-detects first local model)",
                                                    "测试模型（可选，留空将自动探测首个本地模型）",
                                                )),
                                        )
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(provider_test_model).small(),
                                                provider_test_model,
                                                app_state,
                                            ),
                                        )
                                        .test_support(),
                                )
                                .child({
                                    let url_val = provider_url.read(cx).value().trim().to_ascii_lowercase();
                                    let is_loopback = url_val.is_empty()
                                        || url_val.contains("://127.0.0.1")
                                        || url_val.contains("://localhost")
                                        || url_val.contains("://[::1]")
                                        || url_val.contains("://0.0.0.0");
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(if is_loopback {
                                            palette.text_muted
                                        } else {
                                            palette.warning
                                        })
                                        .child(if is_loopback {
                                            t(locale, UiText::ModalLocalHint)
                                        } else {
                                            tr(
                                                locale,
                                                "Non-loopback endpoint detected: requests will be sent to this remote address rather than staying on localhost.",
                                                "当前地址非本机环回地址：请求将发往该远端主机，而非仅停留在 localhost。",
                                            )
                                        })
                                })
                            })
                            // Tab 3: OAuth 3-Step Login Wizard
                            .when(!is_editing && active_tab == ProviderModalTab::OAuth, |body| {
                                let st_codex_dev = app_state.clone();
                                let st_codex_pkce = app_state.clone();
                                let st_claude_pkce = app_state.clone();
                                let st_oauth_complete = app_state.clone();
                                let st_oauth_cancel = app_state.clone();
                                let oauth_in_sub = oauth_code.clone();

                                body.child(
                                    v_flex()
                                        .gap_2()
                                        .when(pending_oauth.is_none(), |launch| {
                                            let st_scan_from_oauth = app_state.clone();
                                            launch
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_muted)
                                                        .child(tr(
                                                            locale,
                                                            "Sign in with your Codex/ChatGPT or Claude subscription, or import existing local credentials.",
                                                            "登录 Codex/ChatGPT 或 Claude 订阅账号，或直接导入本机已有凭据。",
                                                        )),
                                                )
                                                .child(
                                                    v_flex()
                                                        .gap_2()
                                                        .child(
                                                            action_button(
                                                                "modal-oauth-codex-device",
                                                                tr(
                                                                    locale,
                                                                    "Codex OAuth (Device Code — best for headless/SSH)",
                                                                    "Codex OAuth（设备码 — 适合远程/无浏览器环境）",
                                                                ),
                                                                ControlTone::Secondary,
                                                                ControlSize::Default,
                                                                palette,
                                                            )
                                                            .w_full()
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
                                                                "modal-oauth-codex-pkce",
                                                                tr(
                                                                    locale,
                                                                    "Codex OAuth (Browser — opens local browser callback)",
                                                                    "Codex OAuth（浏览器 — 本机弹窗自动回调）",
                                                                ),
                                                                ControlTone::Secondary,
                                                                ControlSize::Default,
                                                                palette,
                                                            )
                                                            .w_full()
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
                                                                "modal-oauth-claude-pkce",
                                                                t(locale, UiText::ProvidersOAuthClaude),
                                                                ControlTone::Secondary,
                                                                ControlSize::Default,
                                                                palette,
                                                            )
                                                            .w_full()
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
                                                        )
                                                        .child(
                                                            action_button(
                                                                "modal-oauth-scan-local",
                                                                tr(
                                                                    locale,
                                                                    "Scan & import existing ~/.codex / ~/.claude credentials…",
                                                                    "扫描并导入本机 ~/.codex / ~/.claude 凭据…",
                                                                ),
                                                                ControlTone::Ghost,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .w_full()
                                                            .on_click(move |_, _, cx| {
                                                                st_scan_from_oauth.update(cx, |s, cx| {
                                                                    s.store.add_provider_open = false;
                                                                    s.store.credential_scan_modal_open = true;
                                                                    s.scan_local_credentials(cx);
                                                                    cx.notify();
                                                                });
                                                            }),
                                                        ),
                                                )
                                        })
                                        .when_some(pending_oauth.clone(), |wizard, flow| {
                                            let is_device = flow.auth_method == "device_auth";
                                            let link_url = flow
                                                .authorize_url
                                                .clone()
                                                .or_else(|| flow.verification_uri.clone());
                                            let copy_url_val = link_url.clone().unwrap_or_default();
                                            wizard.child(
                                                v_flex()
                                                    .id("res-oauth-flow-panel")
                                                    .p_3()
                                                    .gap_2p5()
                                                    .rounded_xl()
                                                    .bg(palette.bg_canvas)
                                                    .border_1()
                                                    .border_color(palette.border_subtle)
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .items_center()
                                                            .child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(motion::animate_pulse(
                                                                        div()
                                                                            .size(px(7.0))
                                                                            .rounded_full()
                                                                            .bg(palette.accent),
                                                                        "anim-oauth-wizard-dot",
                                                                        0.35,
                                                                        1100,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(palette.fonts.sm)
                                                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                                            .text_color(palette.text_primary)
                                                                            .child(format!(
                                                                                "{} ({})",
                                                                                flow.label, flow.auth_method
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                action_button(
                                                                    "res-oauth-cancel",
                                                                    t(locale, UiText::ProvidersCancel),
                                                                    ControlTone::Ghost,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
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
                                                                        .text_size(palette.fonts.xs)
                                                                        .text_color(palette.text_secondary)
                                                                        .child(tr(
                                                                            locale,
                                                                            "Step 1 · Device Code:",
                                                                            "第 1 步 · 设备码:",
                                                                        )),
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
                                                                        .text_size(palette.fonts.micro)
                                                                        .text_color(palette.text_muted)
                                                                        .child(url),
                                                                )
                                                                .child(
                                                                    crate::ui::controls::QuietCopyButton::new(
                                                                        "res-oauth-copy-url",
                                                                        t(locale, UiText::ProvidersOAuthCopyUrl),
                                                                        copy_url_val,
                                                                        ControlTone::Secondary,
                                                                        ControlSize::Compact,
                                                                        palette,
                                                                    ),
                                                                ),
                                                        )
                                                    })
                                                    .when(!is_device, |p| {
                                                        p.child(
                                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                                Input::new(oauth_code).small(),
                                                                oauth_code,
                                                                app_state,
                                                            ),
                                                        )
                                                    })
                                                    .when_some(flow.error.clone(), |p, err| {
                                                        p.child(
                                                            div()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(palette.danger)
                                                                .child(err),
                                                        )
                                                    })
                                                    .child(
                                                        h_flex().justify_end().child(
                                                            action_button(
                                                                "res-oauth-complete",
                                                                if flow.busy {
                                                                    t(locale, UiText::ProvidersOAuthCompleting)
                                                                } else if is_device {
                                                                    t(locale, UiText::ProvidersOAuthPollDevice)
                                                                } else {
                                                                    t(locale, UiText::ProvidersOAuthComplete)
                                                                },
                                                                ControlTone::Primary,
                                                                ControlSize::Default,
                                                                palette,
                                                            )
                                                            .disabled(flow.busy)
                                                            .on_click(move |_, _, cx| {
                                                                let raw = oauth_in_sub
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
                                        }),
                                )
                            })
                            // Test Connection / Local Probe Result feedback
                            .when_some(test_result, |body, res| {
                                let (is_ok, msg) = match res {
                                    Ok(ok_msg) => (true, ok_msg),
                                    Err(err_msg) => (false, err_msg),
                                };
                                body.child(
                                    h_flex()
                                        .id("add-prov-test-feedback")
                                        .px_3()
                                        .py_2()
                                        .gap_2()
                                        .items_center()
                                        .rounded_xl()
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
                                        )
                                        .test_support(),
                                )
                            })
                            // Inline Validation / Server Error Banner
                            .when_some(add_error, |body, err_msg| {
                                body.child(
                                    h_flex()
                                        .id("add-prov-error")
                                        .px_3()
                                        .py_2()
                                        .gap_2()
                                        .items_center()
                                        .rounded_xl()
                                        .bg(palette.danger_soft)
                                        .border_1()
                                        .border_color(palette.danger.opacity(0.32))
                                        .child(
                                            Icon::new(LucideIcon::CircleAlert)
                                                .size(palette.icon(13.5))
                                                .text_color(palette.danger),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.danger)
                                                .child(err_msg),
                                        )
                                        .test_support(),
                                )
                            }),
                    )
                    // Fixed Modal Footer (Left: Test Connection / Probe, Right: Cancel + Primary Save)
                    .child(
                        h_flex()
                            .px_5()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .bg(palette.bg_surface_elevated)
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div().when(
                                    is_editing
                                        || active_tab != ProviderModalTab::OAuth,
                                    |slot| {
                                        slot.child(
                                            action_button(
                                                "add-prov-test",
                                                if testing {
                                                    t(locale, UiText::ModalTesting)
                                                } else {
                                                    t(locale, UiText::ModalTestConnection)
                                                },
                                                ControlTone::Secondary,
                                                ControlSize::Default,
                                                palette,
                                            )
                                            .disabled(testing)
                                            .on_click(move |_, _, cx| {
                                                let raw_url =
                                                    url_for_test.read(cx).value().to_string();
                                                let effective_url = if raw_url.trim().is_empty() {
                                                    fallback_url_for_test.clone()
                                                } else {
                                                    raw_url.trim().to_owned()
                                                };
                                                let raw_key =
                                                    key_for_test.read(cx).value().to_string();
                                                let key_opt = (!raw_key.trim().is_empty())
                                                    .then(|| raw_key.trim().to_owned());
                                                let raw_model =
                                                    model_for_test.read(cx).value().to_string();
                                                let effective_model = if raw_model.trim().is_empty()
                                                {
                                                    fallback_model_for_test.clone()
                                                } else {
                                                    raw_model.trim().to_owned()
                                                };
                                                let eid = edit_id_for_test.clone();
                                                let proto = proto_for_test.clone();
                                                st_test.update(cx, |s, cx| {
                                                    s.probe_provider_modal_connection(
                                                        eid,
                                                        effective_url,
                                                        proto,
                                                        key_opt,
                                                        effective_model,
                                                        is_local_tab,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                    },
                                ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        action_button(
                                            "add-prov-cancel",
                                            t(locale, UiText::ProvidersCancel),
                                            ControlTone::Ghost,
                                            ControlSize::Default,
                                            palette,
                                        )
                                        .disabled(submitting)
                                        .on_click(move |_, _, cx| {
                                            st_cancel.update(cx, |s, cx| {
                                                s.store.add_provider_open = false;
                                                s.store.editing_provider_id = None;
                                                s.store.add_provider_error = None;
                                                s.store.provider_modal_test_result = None;
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .when(
                                        is_editing || active_tab != ProviderModalTab::OAuth,
                                        |right| {
                                            right.child(
                                                action_button(
                                                    "add-prov-submit",
                                                    if submitting {
                                                        t(locale, UiText::ProvidersSaving)
                                                    } else if is_editing {
                                                        tr(locale, "Save Changes", "保存更改")
                                                    } else {
                                                        t(locale, UiText::ProvidersAddProvider)
                                                    },
                                                    ControlTone::Primary,
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .disabled(submitting)
                                                .on_click(move |_, window, cx| {
                                                        let raw_name = name_for_sub
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        let raw_url = url_for_sub
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        let raw_key = key_for_sub
                                                            .read(cx)
                                                            .value()
                                                            .to_string();

                                                        let effective_url =
                                                            if raw_url.trim().is_empty() {
                                                                fallback_url.clone()
                                                            } else {
                                                                raw_url.trim().to_owned()
                                                            };
                                                        if effective_url.is_empty()
                                                            || (!effective_url
                                                                .starts_with("http://")
                                                                && !effective_url
                                                                    .starts_with("https://"))
                                                        {
                                                            st_submit.update(cx, |s, cx| {
                                                                s.store.add_provider_error = Some(
                                                                    tr(
                                                                        locale,
                                                                        "Please enter a valid API Base URL starting with http:// or https://",
                                                                        "请输入以 http:// 或 https:// 开头的有效 API Base URL",
                                                                    )
                                                                    .to_owned(),
                                                                );
                                                                cx.notify();
                                                            });
                                                            return;
                                                        }

                                                        let clean_name =
                                                            if raw_name.trim().is_empty() {
                                                                fallback_name.clone()
                                                            } else {
                                                                raw_name.trim().to_owned()
                                                            };
                                                        let key_opt = (!raw_key.trim().is_empty())
                                                            .then(|| raw_key.trim().to_owned());
                                                        if key_opt.is_some() {
                                                            key_for_sub.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                        }
                                                        if let Some(eid) = edit_id_for_sub.clone() {
                                                            let patch = UpdateGatewayProviderRequest {
                                                                name: clean_name,
                                                                base_url: effective_url,
                                                                protocol: submit_proto.clone(),
                                                                local: is_local_tab,
                                                            };
                                                            st_submit.update(cx, |s, cx| {
                                                                s.update_gateway_provider_and_key(
                                                                    eid,
                                                                    patch,
                                                                    key_opt,
                                                                    cx,
                                                                );
                                                            });
                                                        } else {
                                                            let id = slugify_provider_id(
                                                                &clean_name,
                                                                &fallback_id,
                                                            );
                                                            let req = CreateGatewayProviderRequest {
                                                                id,
                                                                name: clean_name,
                                                                base_url: effective_url,
                                                                protocol: submit_proto.clone(),
                                                                local: is_local_tab,
                                                                discovered_models: None,
                                                            };
                                                            st_submit.update(cx, |s, cx| {
                                                                s.create_gateway_provider_with_key(
                                                                    req,
                                                                    key_opt,
                                                                    true,
                                                                    cx,
                                                                );
                                                            });
                                                        }
                                                    }),
                                            )
                                        },
                                    ),
                            ),
                    )
                    .test_support(),
                "anim-add-prov-modal",
            )),
        "anim-add-prov-backdrop",
    )
}

/// Centered Detected Local Credentials Scan & Import Modal (`w(px(620.0))`, zero horizontal overflow).
pub fn render_credential_scan_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let scanning = store.scanning_local_credentials;
    let detected = store.detected_local_credentials.clone();
    let importing_cred_id = store.importing_credential_id.clone();

    let existing_ready_ids: HashSet<String> = store
        .live_providers
        .iter()
        .filter(|p| p.key_stored || p.is_local())
        .map(|p| p.id.clone())
        .chain(
            store
                .live_subscriptions
                .iter()
                .filter(|s| s.token_stored && s.enabled)
                .map(|s| s.id.clone()),
        )
        .collect();
    let unimported_count = detected
        .iter()
        .filter(|c| !existing_ready_ids.contains(&c.provider_id))
        .count();

    let st_bg = app_state.clone();
    let st_close_x = app_state.clone();
    let st_close_btn = app_state.clone();
    let st_rescan = app_state.clone();
    let st_import_all = app_state.clone();

    motion::animate_modal_backdrop(
        div()
            .id("cred-scan-backdrop")
            .absolute()
            .inset_0()
            .bg(palette.modal_scrim())
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.credential_scan_modal_open = false;
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("cred-scan-modal")
                    .w(px(620.0))
                    .max_h(px(680.0))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // Two-row Header so title + actions never clip at 18px / 20px font scale
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .px_5()
                            .py_3p5()
                            .gap_1p5()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.fonts.lg)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(match locale {
                                                Locale::ZhCn => {
                                                    format!("本机凭据 ({})", detected.len())
                                                }
                                                Locale::EnUs => {
                                                    format!("Local Credentials ({})", detected.len())
                                                }
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                action_button(
                                                    "cred-modal-rescan",
                                                    if scanning {
                                                        t(locale, UiText::ProvidersScanning)
                                                    } else {
                                                        t(locale, UiText::ProvidersRefresh)
                                                    },
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .disabled(scanning)
                                                .icon(Icon::new(LucideIcon::RefreshCw))
                                                .on_click(move |_, _, cx| {
                                                    st_rescan.update(cx, |s, cx| {
                                                        s.scan_local_credentials(cx);
                                                    });
                                                }),
                                            )
                                            .child(
                                                icon_button(
                                                    "cred-modal-close-x",
                                                    LucideIcon::X,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    st_close_x.update(cx, |s, cx| {
                                                        s.store.credential_scan_modal_open = false;
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::ZhCn => format!(
                                            "发现 {} 项，{} 项待导入 · 来源涵盖本机工具配置、环境变量与本地服务。",
                                            detected.len(),
                                            unimported_count
                                        ),
                                        Locale::EnUs => format!(
                                            "Found {} ({} pending import) · From local tools, env vars, and local servers.",
                                            detected.len(),
                                            unimported_count
                                        ),
                                    }),
                            ),
                    )
                    // Body (`res-detected-creds-section`)
                    .child(
                        div()
                            .id("res-detected-creds-section")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                v_flex()
                                    .id("res-detected-creds-scroll")
                                    .size_full()
                                    .px_5()
                                    .py_3()
                                    .overflow_y_scrollbar()
                                    .when(detected.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .py_8()
                                                .text_center()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(if scanning {
                                                    t(locale, UiText::ProvidersScanning)
                                                } else {
                                                    tr(
                                                        locale,
                                                        "No local credentials found in common agent folders or environment variables. Click Refresh to rescan, or close to add a provider manually.",
                                                        "未在本机常见目录或环境变量中发现可用凭据。可点击「刷新」重试，或关闭后手动添加供应商。",
                                                    )
                                                }),
                                        )
                                    })
                                    .children(detected.iter().map(|cred| {
                                        render_detected_credential_row(
                                            app_state,
                                            cred,
                                            existing_ready_ids.contains(&cred.provider_id),
                                            importing_cred_id.as_deref()
                                                == Some(cred.provider_id.as_str()),
                                            palette,
                                            locale,
                                        )
                                    })),
                            )
                            .test_support(),
                    )
                    // Fixed Footer
                    .child(
                        h_flex()
                            .px_5()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::ZhCn => {
                                            format!("{unimported_count} 项待导入")
                                        }
                                        Locale::EnUs => {
                                            format!("{unimported_count} pending import")
                                        }
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        action_button(
                                            "cred-modal-close",
                                            t(locale, UiText::ModalClose),
                                            ControlTone::Ghost,
                                            ControlSize::Default,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_close_btn.update(cx, |s, cx| {
                                                s.store.credential_scan_modal_open = false;
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .when(unimported_count > 1, |row| {
                                        row.child(
                                            action_button(
                                                "res-import-all-creds",
                                                match locale {
                                                    Locale::ZhCn => format!(
                                                        "导入全部待导入项 ({unimported_count})"
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "Import All Pending ({unimported_count})"
                                                    ),
                                                },
                                                ControlTone::Primary,
                                                ControlSize::Default,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_import_all.update(cx, |s, cx| {
                                                    s.import_all_detected_credentials(cx);
                                                });
                                            }),
                                        )
                                    }),
                            ),
                    )
                    .test_support(),
                "anim-cred-scan-modal",
            )),
        "anim-cred-scan-backdrop",
    )
}

fn render_detected_credential_row(
    app_state: &Entity<AppState>,
    cred: &DetectedLocalCredential,
    already_imported: bool,
    is_busy: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let cred_clone = cred.clone();
    let st_imp = app_state.clone();
    let brand =
        BrandIcon::for_provider_or_model(&format!("{} {}", cred.provider_id, cred.display_name));

    h_flex()
        .w_full()
        .min_w_0()
        .py_2p5()
        .gap_3()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .items_center()
                .gap_2p5()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .child(div().flex_shrink_0().child(render_brand_icon(
                    brand,
                    palette.icon(16.0),
                    palette,
                )))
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
                                        .truncate()
                                        .child(cred.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if cred.kind == DetectedCredentialKind::OAuthSubscription {
                                            palette.accent.opacity(0.32)
                                        } else {
                                            palette.border_subtle
                                        })
                                        .bg(if cred.kind == DetectedCredentialKind::OAuthSubscription {
                                            palette.accent_soft
                                        } else {
                                            palette.bg_row_hover
                                        })
                                        .text_size(palette.fonts.micro)
                                        .text_color(
                                            if cred.kind
                                                == DetectedCredentialKind::OAuthSubscription
                                            {
                                                palette.accent
                                            } else {
                                                palette.text_secondary
                                            },
                                        )
                                        .child(cred.kind.badge_label_for(locale)),
                                )
                                .when(
                                    !(cred.local && cred.masked_key.eq_ignore_ascii_case("local")),
                                    |row| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(cred.masked_key.clone()),
                                        )
                                    },
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(format!("{} · {}", cred.source_label, cred.base_url)),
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
                        .text_size(palette.fonts.xs)
                        .text_color(palette.success)
                        .child(t(locale, UiText::ProvidersImported)),
                )
                .into_any_element()
        } else {
            action_button(
                ElementId::Name(format!("res-import-cred-{}", cred.provider_id).into()),
                if is_busy {
                    t(locale, UiText::ProvidersImporting)
                } else if cred.kind == DetectedCredentialKind::OAuthSubscription {
                    t(locale, UiText::ProvidersImportOAuth)
                } else if cred.local {
                    t(locale, UiText::ProvidersConnectLocal)
                } else {
                    t(locale, UiText::ProvidersImportKeychain)
                },
                ControlTone::Secondary,
                ControlSize::Compact,
                palette,
            )
            .disabled(is_busy)
            .on_click(move |_, _, cx| {
                let c = cred_clone.clone();
                st_imp.update(cx, |s, cx| {
                    s.import_detected_credential(c, cx);
                });
            })
            .into_any_element()
        }))
}

/// Centered destructive confirmation dialog (`w(px(420.0))`).
pub fn render_delete_confirm_modal(
    app_state: &Entity<AppState>,
    target: &DeleteConfirmTarget,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store_ref = &app_state.read(cx).store;
    let locale = store_ref.active_locale();
    let provider_has_stored_key = match target {
        DeleteConfirmTarget::Provider { id, .. } => store_ref
            .live_providers
            .iter()
            .find(|p| p.id == *id)
            .is_some_and(|p| p.key_stored),
        _ => false,
    };
    let (subject, detail) = match target {
        DeleteConfirmTarget::Provider { name, .. } => (
            name.clone(),
            match (locale, provider_has_stored_key) {
                (Locale::ZhCn, true) => {
                    format!("将删除供应商「{name}」的配置，并从系统密钥链中移除已保存的 API 密钥。")
                }
                (Locale::ZhCn, false) => {
                    format!("将删除供应商「{name}」的配置（当前未在密钥链中保存 API 密钥）。")
                }
                (Locale::EnUs, true) => {
                    format!("Delete provider '{name}' and remove its stored Keychain API key?")
                }
                (Locale::EnUs, false) => {
                    format!("Delete provider '{name}'? (No Keychain API key is stored for it.)")
                }
            },
        ),
        DeleteConfirmTarget::Subscription { label, .. } => (
            label.clone(),
            match locale {
                Locale::ZhCn => format!("将从 qioqiod 移除 OAuth 订阅账号「{label}」。"),
                Locale::EnUs => format!("Remove OAuth subscription account '{label}' from qioqiod?"),
            },
        ),
        DeleteConfirmTarget::Project {
            name, thread_count, ..
        } => (
            name.clone(),
            match (locale, *thread_count) {
                (Locale::ZhCn, 0) => {
                    format!("从 QioQio 移除项目「{name}」？不会删除磁盘上的本地或远程文件。")
                }
                (Locale::ZhCn, n) => format!(
                    "从 QioQio 移除项目「{name}」及其关联的 {n} 条对话记录？不会删除磁盘上的本地或远程文件。"
                ),
                (Locale::EnUs, 0) => format!(
                    "Remove project '{name}' from QioQio? Local and remote files on disk will not be deleted."
                ),
                (Locale::EnUs, 1) => format!(
                    "Remove project '{name}' and its 1 thread from QioQio? Local and remote files on disk will not be deleted."
                ),
                (Locale::EnUs, n) => format!(
                    "Remove project '{name}' and its {n} threads from QioQio? Local and remote files on disk will not be deleted."
                ),
            },
        ),
        DeleteConfirmTarget::Asset {
            title,
            storage_mode,
            delete_source_file,
            ..
        } => (
            title.clone(),
            match (locale, storage_mode, *delete_source_file) {
                (Locale::ZhCn, qioqio_assets::StorageMode::ExternalRef, false) => format!(
                    "仅从资产空间移除外部引用「{title}」及其关联关系，不会影响磁盘上的原始文件。"
                ),
                (Locale::ZhCn, qioqio_assets::StorageMode::ExternalRef, true) => format!(
                    "将移除外部引用「{title}」，并同时将磁盘上的原始文件移入回收站（无法移入回收站时永久删除）。"
                ),
                (Locale::ZhCn, qioqio_assets::StorageMode::ManagedBlob, _) => format!(
                    "确定永久删除资产「{title}」及其托管副本与关联关系吗？此操作无法撤销（不影响导入前的原始文件）。"
                ),
                (Locale::ZhCn, qioqio_assets::StorageMode::Inline, _) => format!(
                    "确定永久删除内联资产「{title}」及其关联关系吗？此操作无法撤销。"
                ),
                (Locale::EnUs, qioqio_assets::StorageMode::ExternalRef, false) => format!(
                    "Remove external-reference asset '{title}' and its links from Asset Space only. The original file on disk will remain untouched."
                ),
                (Locale::EnUs, qioqio_assets::StorageMode::ExternalRef, true) => format!(
                    "Remove '{title}' and move the original file on disk to Trash (or permanently delete it if Trash is unavailable)."
                ),
                (Locale::EnUs, qioqio_assets::StorageMode::ManagedBlob, _) => format!(
                    "Permanently delete asset '{title}', its managed copy, and its links? This cannot be undone (pre-import original files are untouched)."
                ),
                (Locale::EnUs, qioqio_assets::StorageMode::Inline, _) => format!(
                    "Permanently delete inline asset '{title}' and its links? This cannot be undone."
                ),
            },
        ),
        DeleteConfirmTarget::AssetsBatch {
            ids,
            titles,
            external_ref_paths,
            delete_source_files,
            ..
        } => {
            let count = ids.len();
            let ext_count = external_ref_paths.len();
            let preview = titles
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(if locale == Locale::ZhCn { "、" } else { ", " });
            let suffix = if titles.len() > 3 {
                match locale {
                    Locale::ZhCn => format!(" 等 {count} 项"),
                    Locale::EnUs => format!(" and {} more", titles.len() - 3),
                }
            } else {
                String::new()
            };
            let subject = match locale {
                Locale::ZhCn => format!("{count} 项资产"),
                Locale::EnUs => format!("{count} assets"),
            };
            let detail = match (locale, ext_count, *delete_source_files) {
                (Locale::ZhCn, 0, _) => format!(
                    "确定永久删除已选的 {count} 项资产（{preview}{suffix}）及其托管副本和关联关系吗？此操作无法撤销（不影响导入前的原始文件）。"
                ),
                (Locale::ZhCn, ext, false) if ext == count => format!(
                    "仅从资产空间移除已选的 {count} 项外部引用（{preview}{suffix}）及其关联关系，不会影响磁盘上的原始文件。"
                ),
                (Locale::ZhCn, ext, true) if ext == count => format!(
                    "将移除已选的 {count} 项外部引用（{preview}{suffix}），并同时将对应的 {ext} 个磁盘原始文件移入回收站。"
                ),
                (Locale::ZhCn, ext, false) => format!(
                    "确定处理已选的 {count} 项资产（{preview}{suffix}）？其中 {ext} 项外部引用仅移除索引（不删磁盘原文件），其余托管副本/内联资产将被永久删除。"
                ),
                (Locale::ZhCn, ext, true) => format!(
                    "将永久删除托管副本/内联资产，并同时将 {ext} 项外部引用对应的磁盘原始文件移入回收站（{preview}{suffix}）。"
                ),
                (Locale::EnUs, 0, _) => format!(
                    "Permanently delete {count} selected assets ({preview}{suffix}), their managed copies, and links? This cannot be undone (pre-import originals are untouched)."
                ),
                (Locale::EnUs, ext, false) if ext == count => format!(
                    "Remove {count} selected external-reference links ({preview}{suffix}) from Asset Space only. Original files on disk remain untouched."
                ),
                (Locale::EnUs, ext, true) if ext == count => format!(
                    "Remove {count} selected links ({preview}{suffix}) and move their {ext} original file(s) on disk to Trash."
                ),
                (Locale::EnUs, ext, false) => format!(
                    "Process {count} selected assets ({preview}{suffix})? {ext} external reference(s) will remove the index only; remaining managed copies/inline items will be permanently deleted."
                ),
                (Locale::EnUs, ext, true) => format!(
                    "Permanently delete managed/inline assets and move {ext} external-reference source file(s) on disk to Trash ({preview}{suffix})."
                ),
            };
            (subject, detail)
        }
        DeleteConfirmTarget::ResetConfig => (
            tr(locale, "Desktop Preferences", "桌面端偏好").to_owned(),
            tr(
                locale,
                "Resets UI appearance, language, typography, and composer preferences back to defaults. Saved providers, API keys, projects, and chat history are not affected.",
                "将重置主题外观、语言、字体与输入栏偏好为默认值，立即生效；已保存的供应商、API 密钥、项目和历史对话不受影响。",
            )
            .to_owned(),
        ),
        DeleteConfirmTarget::RestoreProxy => (
            tr(locale, "System Proxy", "系统代理").to_owned(),
            tr(
                locale,
                "Run emergency system proxy restore now?",
                "立即执行系统代理紧急恢复吗？",
            )
            .to_owned(),
        ),
    };
    let external_source_opt_in: Option<(bool, Vec<String>)> = match target {
        DeleteConfirmTarget::Asset {
            storage_mode: qioqio_assets::StorageMode::ExternalRef,
            external_path: Some(path),
            delete_source_file,
            ..
        } => Some((*delete_source_file, vec![path.clone()])),
        DeleteConfirmTarget::AssetsBatch {
            external_ref_paths,
            delete_source_files,
            ..
        } if !external_ref_paths.is_empty() => {
            Some((*delete_source_files, external_ref_paths.clone()))
        }
        _ => None,
    };
    let modal_heading_prefix = match target {
        DeleteConfirmTarget::Asset {
            storage_mode: qioqio_assets::StorageMode::ExternalRef,
            delete_source_file: false,
            ..
        } => tr(locale, "Remove link", "移除引用"),
        DeleteConfirmTarget::Asset {
            storage_mode: qioqio_assets::StorageMode::ExternalRef,
            delete_source_file: true,
            ..
        } => tr(locale, "Delete source file", "删除原文件"),
        DeleteConfirmTarget::AssetsBatch {
            ids,
            external_ref_paths,
            delete_source_files: false,
            ..
        } if external_ref_paths.len() == ids.len() => tr(locale, "Remove links", "移除引用"),
        DeleteConfirmTarget::AssetsBatch {
            delete_source_files: true,
            ..
        } => tr(locale, "Delete with source files", "删除并移除原文件"),
        DeleteConfirmTarget::Asset { .. } | DeleteConfirmTarget::AssetsBatch { .. } => {
            tr(locale, "Confirm Delete", "确认删除")
        }
        DeleteConfirmTarget::Provider { .. } => tr(locale, "Delete", "删除"),
        DeleteConfirmTarget::ResetConfig => tr(locale, "Reset", "恢复默认"),
        DeleteConfirmTarget::RestoreProxy => tr(locale, "Restore", "恢复"),
        _ => t(locale, UiText::ModalDeleteTitle),
    };
    let modal_heading = match target {
        DeleteConfirmTarget::Provider { name, .. } => match locale {
            Locale::ZhCn => format!("删除 {name}？"),
            Locale::EnUs => format!("Delete {name}?"),
        },
        DeleteConfirmTarget::ResetConfig => {
            tr(locale, "Reset Desktop Preferences?", "恢复默认偏好？").to_owned()
        }
        DeleteConfirmTarget::RestoreProxy => {
            tr(locale, "Restore System Proxy?", "立即恢复系统代理？").to_owned()
        }
        _ => format!("{modal_heading_prefix} · {subject}"),
    };
    let confirm_btn_label = match target {
        DeleteConfirmTarget::Provider { .. } if provider_has_stored_key => {
            tr(locale, "Delete Provider & Key", "删除配置和密钥")
        }
        DeleteConfirmTarget::Provider { .. } => tr(locale, "Delete Provider", "删除供应商"),
        DeleteConfirmTarget::Subscription { .. } => tr(locale, "Remove Account", "移除账号"),
        DeleteConfirmTarget::ResetConfig => tr(locale, "Reset Preferences", "恢复默认偏好"),
        DeleteConfirmTarget::RestoreProxy => tr(locale, "Restore Proxy", "立即恢复代理"),
        DeleteConfirmTarget::Asset {
            storage_mode: qioqio_assets::StorageMode::ExternalRef,
            delete_source_file: false,
            ..
        } => tr(locale, "Remove link only", "仅移除引用"),
        DeleteConfirmTarget::Asset {
            storage_mode: qioqio_assets::StorageMode::ExternalRef,
            delete_source_file: true,
            ..
        } => tr(locale, "Remove & trash file", "移除并删除原文件"),
        DeleteConfirmTarget::AssetsBatch {
            ids,
            external_ref_paths,
            delete_source_files: false,
            ..
        } if external_ref_paths.len() == ids.len() => tr(locale, "Remove links only", "仅移除引用"),
        DeleteConfirmTarget::AssetsBatch {
            delete_source_files: true,
            ..
        } => tr(locale, "Delete & trash files", "删除并移除原文件"),
        DeleteConfirmTarget::Project { .. } => tr(locale, "Remove project", "移除项目"),
        _ => t(locale, UiText::ModalDeleteConfirm),
    };
    let target_ok = target.clone();
    let st_bg = app_state.clone();
    let st_cancel = app_state.clone();
    let st_ok = app_state.clone();
    let st_toggle_src = app_state.clone();

    motion::animate_modal_backdrop(
        div()
            .id("delete-confirm-backdrop")
            .absolute()
            .inset_0()
            .bg(palette.modal_scrim())
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.delete_confirm_modal = None;
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("delete-confirm-modal")
                    .w(px(420.0))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        v_flex()
                            .p_5()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(LucideIcon::TriangleAlert)
                                            .size(palette.icon(16.0))
                                            .text_color(palette.danger),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.lg)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(modal_heading),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(detail),
                            )
                            .when_some(external_source_opt_in, |col, (checked, paths)| {
                                let label = if paths.len() == 1 {
                                    tr(
                                        locale,
                                        "Also move the original file on disk to Trash",
                                        "同时将磁盘上的原始文件移入回收站",
                                    )
                                    .to_owned()
                                } else {
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "同时将这 {} 个磁盘原始文件移入回收站",
                                            paths.len()
                                        ),
                                        Locale::EnUs => format!(
                                            "Also move these {} original files on disk to Trash",
                                            paths.len()
                                        ),
                                    }
                                };
                                let path_preview = if paths.len() == 1 {
                                    paths[0].clone()
                                } else {
                                    let shown: Vec<&str> =
                                        paths.iter().take(2).map(String::as_str).collect();
                                    if paths.len() > 2 {
                                        format!("{} (+{})", shown.join(", "), paths.len() - 2)
                                    } else {
                                        shown.join(", ")
                                    }
                                };
                                col.child(
                                    v_flex()
                                        .id("delete-confirm-source-file-toggle")
                                        .mt_1()
                                        .p_2p5()
                                        .gap_1()
                                        .cursor_pointer()
                                        .rounded_md()
                                        .bg(if checked {
                                            palette.danger_soft
                                        } else {
                                            palette.bg_canvas
                                        })
                                        .border_1()
                                        .border_color(if checked {
                                            palette.danger.opacity(0.45)
                                        } else {
                                            palette.border_subtle
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_toggle_src.update(cx, |s, cx| {
                                                match s.store.delete_confirm_modal.as_mut() {
                                                    Some(DeleteConfirmTarget::Asset {
                                                        delete_source_file,
                                                        ..
                                                    }) => {
                                                        *delete_source_file = !*delete_source_file;
                                                    }
                                                    Some(DeleteConfirmTarget::AssetsBatch {
                                                        delete_source_files,
                                                        ..
                                                    }) => {
                                                        *delete_source_files =
                                                            !*delete_source_files;
                                                    }
                                                    _ => {}
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .size(px(16.0))
                                                        .flex_shrink_0()
                                                        .rounded_sm()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .bg(if checked {
                                                            palette.danger
                                                        } else {
                                                            palette.bg_surface
                                                        })
                                                        .border_1()
                                                        .border_color(if checked {
                                                            palette.danger
                                                        } else {
                                                            palette.text_muted.opacity(0.45)
                                                        })
                                                        .when(checked, |b| {
                                                            b.child(
                                                                Icon::new(LucideIcon::Check)
                                                                    .size(palette.icon(10.5))
                                                                    .text_color(palette.on_accent),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(if checked {
                                                            gpui_kit::FontWeight::MEDIUM
                                                        } else {
                                                            gpui_kit::FontWeight::NORMAL
                                                        })
                                                        .text_color(if checked {
                                                            palette.danger
                                                        } else {
                                                            palette.text_primary
                                                        })
                                                        .child(label),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .pl(px(24.0))
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(path_preview),
                                        )
                                        .test_support(),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .px_5()
                            .py_3()
                            .gap_2()
                            .justify_end()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                action_button(
                                    "delete-confirm-cancel",
                                    t(locale, UiText::ProvidersCancel),
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.delete_confirm_modal = None;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "delete-confirm-ok",
                                    confirm_btn_label,
                                    ControlTone::Danger,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                        let tgt = target_ok.clone();
                                        st_ok.update(cx, |s, cx| {
                                            s.store.delete_confirm_modal = None;
                                            match tgt {
                                                DeleteConfirmTarget::Provider { id, .. } => {
                                                    s.delete_gateway_provider(id, cx);
                                                }
                                                DeleteConfirmTarget::Subscription { id, .. } => {
                                                    s.delete_subscription_account(id, cx);
                                                }
                                                DeleteConfirmTarget::Project { id, .. } => {
                                                    match s.store.remove_project(&id) {
                                                        Ok(()) => {
                                                            s.refresh_live_git_diff(cx);
                                                        }
                                                        Err(err) => {
                                                            let detail = if err.contains("Stop active sessions") {
                                                                tr(
                                                                    locale,
                                                                    "Stop active sessions in this project before removing it.",
                                                                    "请先停止该项目下正在运行的对话后再删除。",
                                                                )
                                                                .to_owned()
                                                            } else {
                                                                err
                                                            };
                                                            s.store.push_toast(
                                                                ToastLevel::Warning,
                                                                tr(
                                                                    locale,
                                                                    "Cannot delete project",
                                                                    "无法删除项目",
                                                                ),
                                                                Some(detail),
                                                            );
                                                        }
                                                    }
                                                }
                                                DeleteConfirmTarget::Asset {
                                                    id,
                                                    scope,
                                                    delete_source_file,
                                                    ..
                                                } => {
                                                    let _ = s.store.delete_asset_with_options(
                                                        scope,
                                                        &id,
                                                        delete_source_file,
                                                    );
                                                }
                                                DeleteConfirmTarget::AssetsBatch {
                                                    scope,
                                                    ids,
                                                    delete_source_files,
                                                    ..
                                                } => {
                                                    let _ = s.store.delete_assets_batch_with_options(
                                                        scope,
                                                        &ids,
                                                        delete_source_files,
                                                    );
                                                }
                                                DeleteConfirmTarget::ResetConfig => {
                                                    s.store.config = Default::default();
                                                    s.store.save_config();
                                                    s.store.push_toast(
                                                        ToastLevel::Info,
                                                        tr(
                                                            locale,
                                                            "Desktop preferences reset",
                                                            "桌面端偏好已重置",
                                                        ),
                                                        None,
                                                    );
                                                }
                                                DeleteConfirmTarget::RestoreProxy => {
                                                    s.emergency_restore_proxy_offline(cx);
                                                }
                                            }
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                    .test_support(),
                "anim-delete-confirm-modal",
            )),
        "anim-delete-confirm-backdrop",
    )
}
