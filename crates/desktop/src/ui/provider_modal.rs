mod form;
mod limits;
pub use limits::LimitInputs;
pub(crate) use form::origin;

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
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
        name: "",
        base_url: "",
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
    pub fn title_for(&self, locale: Locale) -> &'static str {
        match (self.id, locale) {
            ("antigravity-reverse-proxy", Locale::ZhCn) => "Antigravity（反向代理）",
            _ => self.title,
        }
    }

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

/// Centered Add / Edit Provider + OAuth Wizard modal.
#[allow(clippy::too_many_arguments)]
pub fn render_provider_modal(
    app_state: &Entity<AppState>,
    provider_name: &Entity<InputState>,
    provider_url: &Entity<InputState>,
    add_provider_key: &Entity<InputState>,
    provider_test_model: &Entity<InputState>,
    limits: &LimitInputs,
    oauth_code: &Entity<InputState>,
    palette: &DesktopPalette,
    window: &mut Window,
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
    let preferred_width = px(560.) * palette.ui_scale.min(1.35);
    let width = (window.viewport_size().width - px(32.)).clamp(px(0.), preferred_width);
    let max_height = (window.viewport_size().height - px(32.)).clamp(px(0.), px(852.));
    let form = form::Form {
        app: app_state,
        name: provider_name,
        url: provider_url,
        key: add_provider_key,
        model: provider_test_model,
        limits,
        palette,
        locale,
    };
    let url_value = provider_url.read(cx).value();
    let endpoint = form::endpoint(url_value.as_ref());
    let destination = endpoint.as_ref().map(url::Url::origin);
    let selected = form::selected_template(tpl_idx, url_value.as_ref());
    let existing = editing_id.as_ref().and_then(|id| store.live_providers.iter().find(|p| &p.id == id));
    let changes = limits.changes(
        provider_test_model.read(cx).value().as_ref(),
        existing.map(|p| &p.model_limits),
        locale,
        cx,
    );
    let limit_error = changes.as_ref().err().copied();
    let model_limits = changes.unwrap_or_default();
    let changed_saved_target = existing.is_some_and(|p| {
        p.key_stored && origin(&p.base_url) != destination
    });
    let has_key = !add_provider_key.read(cx).value().trim().is_empty();
    let invalid_target = endpoint.is_none() || (has_key && store.provider_key_origin != destination);
    let requires_key = changed_saved_target && !has_key;
    let target_label = destination.as_ref().map(url::Origin::ascii_serialization);
    let invalid_address_hint = || {
        div().id("add-prov-invalid-url")
            .text_size(palette.fonts.xs).text_color(palette.warning)
            .child(tr(locale, "Enter an HTTP or HTTPS base URL without credentials, query or fragment.",
                "请输入 HTTP 或 HTTPS 服务地址，不含账号、查询参数或片段。")).test_support()
    };
    let has_name = !provider_name.read(cx).value().trim().is_empty();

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
        let k_in = add_provider_key.clone();
        let m_in = provider_test_model.clone();
        let fields = limits.clone();
        h_flex()
            .id(id)
            .flex_1()
            .cursor_pointer()
            .h(palette.controls.default_h)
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
                if selected {
                    return;
                }
                let local = tab == ProviderModalTab::LocalServer;
                let restore_api = st.read(cx).store.provider_modal_tab == ProviderModalTab::LocalServer;
                if local || restore_api {
                    fields.load(Default::default(), window, cx);
                    let t = &PROVIDER_TEMPLATES[tpl_idx];
                    n_in.update(cx, |i, cx| i.set_value(if local { "Local Ollama" } else { t.name }, window, cx));
                    u_in.update(cx, |i, cx| i.set_value(if local { "http://127.0.0.1:11434/v1" } else { t.base_url }, window, cx));
                    m_in.update(cx, |i, cx| i.set_value(if local { "" } else { t.default_test_model }, window, cx));
                    k_in.update(cx, |i, cx| i.set_value("", window, cx));
                }
                st.update(cx, |s, cx| {
                    s.store.provider_modal_tab = tab;
                    s.store.invalidate_provider_probe();
                    if local {
                        s.store.add_provider_protocol = "openai-compat".to_owned();
                    } else if restore_api {
                        s.store.add_provider_protocol = PROVIDER_TEMPLATES[tpl_idx].protocol.to_owned();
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

    let tpl = &PROVIDER_TEMPLATES[selected];
    let is_local_tab = active_tab == ProviderModalTab::LocalServer;
    let fallback_id = if is_local_tab { "local-ollama" } else { tpl.id };
    let current_proto = if add_protocol.trim().is_empty() {
        tpl.protocol.to_owned()
    } else {
        add_protocol
    };

    let url_for_test = provider_url.clone();
    let key_for_test = add_provider_key.clone();
    let model_for_test = provider_test_model.clone();

    let proto_for_test = current_proto.clone();
    let edit_id_for_test = editing_id.clone();

    let name_for_sub = provider_name.clone();
    let url_for_sub = provider_url.clone();
    let key_for_sub = add_provider_key.clone();
    let edit_id_for_sub = editing_id;
    let submit_proto = current_proto.clone();

    motion::animate_modal_backdrop(
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("add-prov-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(palette.modal_scrim()),
            window,
            cx,
        )
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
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
                    .w(width)
                    .max_h(max_height)
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Modal Header
                    .child(
                        h_flex()
                            .flex_shrink_0()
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
                                .flex_shrink_0()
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
                            .gap_3()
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
                                    col.child(form.templates(selected, f32::from(width), cx))
                                })
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(locale, "Provider display name", "供应商显示名称")),
                                        )
                                        .child(
                                            form.input("add-prov-name", provider_name, window, cx),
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
                                            form.input("add-prov-url", provider_url, window, cx),
                                        )
                                        .when(invalid_target, |field| field.child(invalid_address_hint())),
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
                                                        s.store.invalidate_provider_probe();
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
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .justify_between()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(div().flex_shrink_0().child(if is_local_tab {
                                                    t(locale, UiText::ProvidersApiKeyOptional)
                                                } else {
                                                    t(locale, UiText::ProvidersApiKeyKeychain)
                                                }))
                                                .flex_wrap()
                                                .when_some(target_label, |row, target| {
                                                    row.child(div().id("add-prov-target").min_w_0()
                                                        .aria_label(target.clone())
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_secondary)
                                                        .child(format!("{} {target}", tr(locale, "Sent to", "发送至")))
                                                        .test_support())
                                                }),
                                        )
                                        .child(form.input("add-prov-key", add_provider_key, window, cx).mask_toggle())
                                        .when(is_editing && !changed_saved_target, |hint| {
                                            hint.child(div().text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(t(locale, UiText::ModalKeyKeepHint)))
                                        })
                                        .when(requires_key, |hint| {
                                            hint.child(div().id("add-prov-new-key-required")
                                                .text_size(palette.fonts.xs).text_color(palette.warning)
                                                .child(tr(locale, "The destination changed. Enter a key for this address.",
                                                    "接收地址已更改，请重新输入该地址的密钥。")).test_support())
                                        }),
                                )
                                .child(form.model_fields(window, cx))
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
                                            let fields = limits.clone();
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
                                                fields.load(Default::default(), window, cx);
                                                m_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                st_l.update(cx, |s, cx| {
                                                    s.store.add_provider_protocol =
                                                        "openai-compat".to_owned();
                                                    s.store.invalidate_provider_probe();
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
                                                .child(tr(locale, "Provider display name", "供应商显示名称")),
                                        )
                                        .child(
                                            form.input("add-prov-name", provider_name, window, cx),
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
                                            form.input("add-prov-url", provider_url, window, cx),
                                        )
                                        .when(invalid_target, |field| field.child(invalid_address_hint())),
                                )
                                .child(form.model_fields(window, cx))
                                .child({
                                    let is_loopback = endpoint.as_ref().is_some_and(form::is_loopback);
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(if is_loopback {
                                            palette.text_muted
                                        } else {
                                            palette.warning
                                        })
                                        .child(if endpoint.is_none() {
                                            ""
                                        } else if is_loopback {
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
                            }),
                    )
                    // Keep the cost notice and the latest outcome next to the actions,
                    // even when the form is scrolled to the templates.
                    .when_some(
                        limit_error.filter(|_| active_tab != ProviderModalTab::OAuth)
                            .map(|msg| ("add-prov-limit-error", Err(msg.to_owned())))
                            .or_else(|| add_error.map(|msg| ("add-prov-error", Err(msg))))
                            .or_else(|| test_result.map(|res| ("add-prov-test-feedback", res))),
                        |panel, (id, result)| panel.child(form.feedback(id, result, max_height)),
                    )
                    .when(active_tab == ProviderModalTab::ApiKey || is_editing, |panel| {
                        panel.child(
                            div()
                                .id("add-prov-test-notice")
                                .flex_shrink_0()
                                .px_5()
                                .py_2()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(tr(
                                    locale,
                                    "Testing may incur charges. Saving a key also checks connectivity.",
                                    "测试会发送一次简短请求，可能产生费用。保存密钥后会自动检查连接。",
                                ))
                                .test_support(),
                        )
                    })
                    // Fixed Modal Footer (Left: Test Connection / Probe, Right: Cancel + Primary Save)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_5()
                            .py_3()
                            .items_center()
                            .justify_between()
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
                                            .disabled(testing || submitting || invalid_target || requires_key)
                                            .on_click(move |_, _, cx| {
                                                let raw_url =
                                                    url_for_test.read(cx).value().to_string();
                                                let effective_url = raw_url.trim().to_owned();
                                                let raw_key =
                                                    key_for_test.read(cx).value().to_string();
                                                let key_opt = (!raw_key.trim().is_empty())
                                                    .then(|| raw_key.trim().to_owned());
                                                let raw_model =
                                                    model_for_test.read(cx).value().to_string();
                                                let effective_model = raw_model.trim().to_owned();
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
                                                        tr(locale, "Save changes", "保存更改")
                                                    } else {
                                                        t(locale, UiText::ProvidersAddProvider)
                                                    },
                                                    ControlTone::Primary,
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .disabled(submitting || invalid_target || requires_key || !has_name || limit_error.is_some())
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

                                                        let effective_url = raw_url.trim().to_owned();
                                                        let clean_name = raw_name.trim().to_owned();
                                                        let id = slugify_provider_id(&clean_name, fallback_id);
                                                        if crate::infra::env_check::is_forbidden_abuse_provider_id(&id)
                                                            || crate::infra::env_check::is_forbidden_abuse_provider_id(&clean_name)
                                                            || crate::infra::env_check::is_forbidden_abuse_provider_id(&effective_url)
                                                        {
                                                            st_submit.update(cx, |s, cx| {
                                                                s.store.add_provider_error =
                                                                    Some(ANTI_ABUSE_TOOLTIP.to_owned());
                                                                cx.notify();
                                                            });
                                                            return;
                                                        }
                                                        if edit_id_for_sub.is_none()
                                                            && st_submit.read(cx).store.live_providers.iter().any(|p| p.id == id)
                                                        {
                                                            st_submit.update(cx, |s, cx| {
                                                                s.store.add_provider_error = Some(tr(locale,
                                                                    "This provider ID already exists. Choose another name or edit the existing provider.",
                                                                    "供应商标识已存在。请更换显示名称，或编辑已有供应商。").to_owned());
                                                                cx.notify();
                                                            });
                                                            return;
                                                        }
                                                        let key_opt = (!raw_key.trim().is_empty())
                                                            .then(|| raw_key.trim().to_owned());
                                                        if key_opt.is_some() {
                                                            key_for_sub.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                        }
                                                        if let Some(eid) = edit_id_for_sub.clone() {
                                                            let patch = UpdateGatewayProviderRequest {
                                                                model_limits: model_limits.clone(),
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
                                                            let req = CreateGatewayProviderRequest {
                                                                model_limits: model_limits.clone(),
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
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let vp = window.viewport_size();
    let scan_w = (vp.width - px(32.0)).min(px(620.0)).max(px(320.0));
    let scan_max_h = (vp.height - px(32.0)).min(px(680.0)).max(px(280.0));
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
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("cred-scan-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(palette.modal_scrim()),
            window,
            cx,
        )
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.credential_scan_modal_open = false;
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("cred-scan-modal")
                    .w(scan_w)
                    .max_h(scan_max_h)
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                                                    format!("Local credentials ({})", detected.len())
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
    window: &Window,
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
            tr(locale, "Confirm delete", "确认删除")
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
            tr(locale, "Reset desktop preferences?", "恢复默认偏好？").to_owned()
        }
        DeleteConfirmTarget::RestoreProxy => {
            tr(locale, "Restore system proxy?", "立即恢复系统代理？").to_owned()
        }
        _ => format!("{modal_heading_prefix} · {subject}"),
    };
    let is_non_destructive_reset = matches!(
        target,
        DeleteConfirmTarget::ResetConfig | DeleteConfirmTarget::RestoreProxy
    );
    let confirm_btn_label = match target {
        DeleteConfirmTarget::Provider { .. } => tr(locale, "Delete provider", "删除供应商"),
        DeleteConfirmTarget::Subscription { .. } => tr(locale, "Remove account", "移除账号"),
        DeleteConfirmTarget::ResetConfig => tr(locale, "Reset preferences", "恢复默认偏好"),
        DeleteConfirmTarget::RestoreProxy => tr(locale, "Restore proxy", "立即恢复代理"),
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
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("delete-confirm-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(palette.modal_scrim()),
            window,
            cx,
        )
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.delete_confirm_modal = None;
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("delete-confirm-modal")
                    .w(px(420.0))
                    .max_w(gpui_kit::relative(0.92))
                    .max_h(gpui_kit::relative(0.90))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        v_flex()
                            .p_5()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(if is_non_destructive_reset {
                                            LucideIcon::RotateCcw
                                        } else {
                                            LucideIcon::TriangleAlert
                                        })
                                        .size(palette.icon(16.0))
                                        .text_color(if is_non_destructive_reset {
                                            palette.accent
                                        } else {
                                            palette.danger
                                        }),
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
                                    if is_non_destructive_reset {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Danger
                                    },
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, window, cx| {
                                        let tgt = target_ok.clone();
                                        let system_is_dark = matches!(
                                            window.appearance(),
                                            gpui_kit::WindowAppearance::Dark
                                                | gpui_kit::WindowAppearance::VibrantDark
                                        );
                                        let apply_theme = st_ok.update(cx, |s, cx| {
                                            s.store.delete_confirm_modal = None;
                                            let mut reset_resolved = None;
                                            match tgt {
                                                DeleteConfirmTarget::Provider { id, .. } => {
                                                    s.delete_gateway_provider(id, cx);
                                                }
                                                DeleteConfirmTarget::Subscription { id, .. } => {
                                                    s.delete_subscription_account(id, cx);
                                                }
                                                DeleteConfirmTarget::Project { id, .. } => {
                                                    match s.store.remove_project_returning_threads(&id) {
                                                        Ok(removed_ids) => {
                                                            if !removed_ids.is_empty() {
                                                                s.pause_and_unbind_schedules_for_deleted_threads(&removed_ids, cx);
                                                            }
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
                                                    s.store.config.language.resolve().sync_gpui_kit();
                                                    s.store.sync_speech_settings();
                                                    s.store.sync_web_viewer_settings();
                                                    s.store.config_reset_gen =
                                                        s.store.config_reset_gen.wrapping_add(1);
                                                    reset_resolved = Some(
                                                        s.store
                                                            .config
                                                            .theme_mode
                                                            .resolve(system_is_dark),
                                                    );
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
                                            reset_resolved
                                        });
                                        if let Some(resolved) = apply_theme {
                                            crate::theme::apply_desktop_theme_resolved(resolved, cx);
                                        }
                                    }),
                            ),
                    )
                    .test_support(),
                "anim-delete-confirm-modal",
            )),
        "anim-delete-confirm-backdrop",
    )
}
