//! Web Research & Browser Extension Research Assist settings section mounted inside
//! `Settings -> Capabilities -> Extensions -> Browser` (keeping the left Settings sidebar intact).

use super::*;
use crate::infra::config::{
    ALLOWED_DESKTOP_WEB_AI_SITES, WEB_RESEARCH_PROVIDER_OPTIONS, is_forbidden_web_ai_site,
};

fn provider_display_label(slug: &str, locale: Locale) -> &'static str {
    match slug {
        "auto" => tr(locale, "Auto (API first -> Browser -> Academic)", "自动（API 优先 → 浏览器 → 学术源）"),
        "deepseek" => tr(locale, "DeepSeek Search & Fetch API", "DeepSeek 搜索与抓取 API"),
        "tavily" => "Tavily Search API",
        "brave" => "Brave Search API",
        "exa" => "Exa Search API",
        "searxng" => tr(locale, "SearXNG (Self-hosted)", "SearXNG（自建）"),
        "custom_json" => tr(locale, "Custom JSON Endpoint", "自定义 JSON 搜索端点"),
        "browser_extension" => tr(locale, "Browser Extension", "浏览器扩展"),
        "public_academic" => tr(locale, "Public Academic (arXiv / OpenAlex / Wikipedia)", "公开学术源（免密钥）"),
        _ => tr(locale, "Auto", "自动"),
    }
}

fn web_ai_site_label(site: &str, locale: Locale) -> &'static str {
    match site {
        "deepseek" => "DeepSeek Web",
        "perplexity" => "Perplexity",
        "kimi" => "Kimi",
        "chatgpt" => "ChatGPT",
        "claude" => "Claude",
        "gemini" => "Gemini",
        "qwen" => tr(locale, "Qwen", "通义千问"),
        "doubao" => tr(locale, "Doubao", "豆包"),
        "yuanbao" => tr(locale, "Yuanbao", "元宝"),
        "grok" => "Grok",
        _ => "Web AI",
    }
}

pub(super) fn render_web_research_settings_section(
    app_state: &Entity<AppState>,
    inputs: Option<&WorkspaceViewInputs<'_>>,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let wr = store.config.web_research.clone();
    let readiness = store.research_channel_readiness(locale);
    let ext_status = store.live_research_extension_status.clone();

    let deepseek_in = inputs.and_then(|i| i.research_deepseek_url).cloned();
    let searxng_in = inputs.and_then(|i| i.research_searxng_url).cloned();
    let custom_in = inputs.and_then(|i| i.research_custom_url).cloned();
    let blocked_in = inputs.and_then(|i| i.research_blocked_domains).cloned();

    let st_prov = app_state.clone();
    let st_save_urls = app_state.clone();
    let st_browser_toggle = app_state.clone();
    let st_web_ai_toggle = app_state.clone();
    let current_provider = wr.primary_search_provider.clone();
    let current_provider_label = provider_display_label(&current_provider, locale);
    let pal = *palette;

    let provider_picker = FloatingPopover::new("ext-research-provider-pop")
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .trigger(select_trigger(
            "ext-research-provider-trigger",
            Some(
                Icon::new(LucideIcon::Search)
                    .size(palette.controls.icon_sm)
                    .text_color(palette.text_secondary)
                    .into_any_element(),
            ),
            current_provider_label,
            px(280.0),
            palette,
        ))
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let cur = current_provider.clone();
            crate::ui::controls::style_floating_bubble(
                v_flex()
                    .w(px(320.0))
                    .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                    .gap(px(2.0))
                    .children(WEB_RESEARCH_PROVIDER_OPTIONS.iter().map(|&slug| {
                        let selected = cur == slug;
                        let st = st_prov.clone();
                        let pop_close = pop.clone();
                        select_menu_row(
                            ElementId::Name(format!("ext-research-prov-{slug}").into()),
                            None,
                            provider_display_label(slug, locale),
                            None,
                            selected,
                            None,
                            &pal,
                            move |window, cx| {
                                st.update(cx, |s, cx| {
                                    let mut next = s.store.config.web_research.clone();
                                    next.primary_search_provider = slug.to_owned();
                                    s.store.save_web_research_settings(next);
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        )
                    })),
                &pal,
            )
        });

    let deepseek_save_in = deepseek_in.clone();
    let searxng_save_in = searxng_in.clone();
    let custom_save_in = custom_in.clone();
    let blocked_save_in = blocked_in.clone();

    let gw_connected = store.http_client.gateway_config().is_some();
    let ext_dot = if ext_status.as_ref().is_some_and(|s| s.online) {
        palette.success
    } else if ext_status.as_ref().is_some_and(|s| s.paired) {
        palette.warning
    } else {
        palette.text_muted
    };
    let ext_line = if let Some(ref st) = ext_status {
        if st.online {
            match locale {
                Locale::ZhCn => format!(
                    "浏览器扩展在线 · {} 个活跃网页 AI 站点",
                    st.active_web_ai_sites.len()
                ),
                Locale::EnUs => format!(
                    "Browser extension online · {} active Web AI site(s)",
                    st.active_web_ai_sites.len()
                ),
            }
        } else if st.paired {
            tr(
                locale,
                "Extension paired, awaiting active browser heartbeat",
                "扩展已配对，等待浏览器心跳上线",
            )
            .to_owned()
        } else {
            tr(
                locale,
                "Extension not paired yet",
                "浏览器扩展尚未配对",
            )
            .to_owned()
        }
    } else {
        tr(
            locale,
            "qioqiod extension status unavailable",
            "暂未获取到 qioqiod 扩展状态",
        )
        .to_owned()
    };

    v_flex()
        .id("ext-web-research-settings")
        .pt_4()
        .gap_4()
        .border_t_1()
        .border_color(palette.border_subtle)
        .child(flat_section_heading(
            tr(locale, "Web Research Channels", "深度研究检索通道"),
            Some(tr(
                locale,
                "Configure API-first web search, optional self-hosted endpoints, and browser extension research assist.",
                "配置 API 优先搜索、可选自建端点以及浏览器插件辅助研究策略。",
            )),
            palette,
        ))
        // Primary provider selector + DeepSeek key reuse notice (flat hairline section)
        .child(
            v_flex()
                .pt_3p5()
                .gap_3()
                .map(|s| crate::ui::controls::style_flat_section(s, palette))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Primary Search Provider", "默认主搜索引擎")),
                                )
                                .child(if readiness.deepseek_key_reused {
                                    crate::ui::controls::status_label(
                                        tr(
                                            locale,
                                            "Reusing DeepSeek key from Models",
                                            "自动复用「模型」中配置的 DeepSeek 密钥",
                                        ),
                                        palette.text_secondary,
                                        palette.success,
                                        palette,
                                    )
                                    .into_any_element()
                                } else {
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Configure DeepSeek in Models or set TAVILY_API_KEY / BRAVE_API_KEY / EXA_API_KEY",
                                            "在「模型」中配置 DeepSeek 密钥，或设置 TAVILY_API_KEY / BRAVE_API_KEY / EXA_API_KEY",
                                        ))
                                        .into_any_element()
                                }),
                        )
                        .child(provider_picker),
                )
                .when_some(deepseek_in, |col, inp| {
                    col.child(labeled_url_field(
                        tr(
                            locale,
                            "DeepSeek Search Base URL (optional override)",
                            "DeepSeek 搜索 Base URL（可选覆写）",
                        ),
                        &inp,
                        app_state,
                        palette,
                    ))
                })
                .when_some(searxng_in, |col, inp| {
                    col.child(labeled_url_field(
                        tr(locale, "SearXNG URL", "SearXNG 服务地址"),
                        &inp,
                        app_state,
                        palette,
                    ))
                })
                .when_some(custom_in, |col, inp| {
                    col.child(labeled_url_field(
                        tr(locale, "Custom JSON Search URL", "自定义 JSON 搜索端点"),
                        &inp,
                        app_state,
                        palette,
                    ))
                })
                .when_some(blocked_in, |col, inp| {
                    col.child(labeled_url_field(
                        tr(
                            locale,
                            "Blocked Domains (comma-separated)",
                            "研究拦截域名黑名单（逗号分隔）",
                        ),
                        &inp,
                        app_state,
                        palette,
                    ))
                })
                .child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .child(
                            action_button(
                                "ext-research-save-urls",
                                tr(locale, "Save Endpoints", "保存检索配置"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let ds = deepseek_save_in
                                    .as_ref()
                                    .map(|i| i.read(cx).value().to_string());
                                let sx = searxng_save_in
                                    .as_ref()
                                    .map(|i| i.read(cx).value().to_string());
                                let cu = custom_save_in
                                    .as_ref()
                                    .map(|i| i.read(cx).value().to_string());
                                let bl = blocked_save_in
                                    .as_ref()
                                    .map(|i| i.read(cx).value().to_string());
                                st_save_urls.update(cx, |s, cx| {
                                    let mut next = s.store.config.web_research.clone();
                                    if let Some(v) = ds {
                                        next.deepseek_search_base_url = Some(v);
                                    }
                                    if let Some(v) = sx {
                                        next.searxng_url = Some(v);
                                    }
                                    if let Some(v) = cu {
                                        next.custom_search_url = Some(v);
                                    }
                                    if let Some(v) = bl {
                                        next.blocked_domains = v
                                            .split(',')
                                            .map(|d| d.trim().to_owned())
                                            .filter(|d| !d.is_empty())
                                            .collect();
                                    }
                                    s.store.save_web_research_settings(next);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Browser extension research toggles + compliant Web AI site allowlist (NEVER Antigravity)
        .child(
            v_flex()
                .pt_3p5()
                .gap_2()
                .map(|s| crate::ui::controls::style_flat_section(s, palette))
                .when(gw_connected || ext_status.is_some(), |col| {
                    col.child(crate::ui::controls::status_label(
                        ext_line,
                        palette.text_secondary,
                        ext_dot,
                        palette,
                    ))
                })
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Browser Extension Research Assist",
                        "启用浏览器扩展辅助研究",
                    ),
                    tr(
                        locale,
                        "Allow research sessions to fall back to collapsed background browser tabs for JS-rendered pages and SERP extraction.",
                        "允许研究对话在动态网页或零密钥场景下使用后台折叠标签组执行检索与正文提取。",
                    ),
                    "ext-research-browser-toggle",
                    wr.browser_research_enabled,
                    palette,
                    move |checked, cx| {
                        st_browser_toggle.update(cx, |s, cx| {
                            let mut next = s.store.config.web_research.clone();
                            next.browser_research_enabled = checked;
                            s.store.save_web_research_settings(next);
                            cx.notify();
                        });
                    },
                ))
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Web AI Cross-Verification Leads",
                        "启用网页端 AI 交叉检索线索",
                    ),
                    tr(
                        locale,
                        "Query selected logged-in Web AI tabs as secondary discovery leads (never modifies your foreground draft).",
                        "按需在独立后台标签中调用已勾选的网页端 AI 站点获取二级线索（不干扰前台对话）。",
                    ),
                    "ext-research-webai-toggle",
                    wr.browser_web_ai_enabled,
                    palette,
                    move |checked, cx| {
                        st_web_ai_toggle.update(cx, |s, cx| {
                            let mut next = s.store.config.web_research.clone();
                            next.browser_web_ai_enabled = checked;
                            s.store.save_web_research_settings(next);
                            cx.notify();
                        });
                    },
                ))
                .child({
                    let selectable_sites: Vec<&str> = ALLOWED_DESKTOP_WEB_AI_SITES
                        .iter()
                        .copied()
                        .filter(|s| !is_forbidden_web_ai_site(s))
                        .collect();
                    let enabled_count = selectable_sites
                        .iter()
                        .filter(|site| wr.allowed_web_ai_sites.iter().any(|s| s == **site))
                        .count();
                    let total_sites = selectable_sites.len();
                    v_flex()
                        .pt_2()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child(tr(
                                            locale,
                                            "Allowed Web AI Research Sites",
                                            "允许协同检索的网页端 AI 站点",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(match locale {
                                            Locale::ZhCn => {
                                                format!("已选 {enabled_count} / {total_sites}")
                                            }
                                            Locale::EnUs => {
                                                format!("{enabled_count} / {total_sites} selected")
                                            }
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Only checked sites receive research queries when Web AI cross-verification is enabled and the browser extension is connected.",
                                    "仅已勾选站点会在启用交叉检索且浏览器扩展已连接时接收研究查询。",
                                )),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1p5()
                                .when(!wr.browser_web_ai_enabled, |row| row.opacity(0.48))
                                .children(selectable_sites.into_iter().map(|site| {
                                    let enabled =
                                        wr.allowed_web_ai_sites.iter().any(|s| s == site);
                                    let st_site = app_state.clone();
                                    let label = web_ai_site_label(site, locale);
                                    h_flex()
                                        .id(ElementId::Name(
                                            format!("ext-research-site-{site}").into(),
                                        ))
                                        .cursor_pointer()
                                        .items_center()
                                        .gap_1p5()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if enabled {
                                            palette.accent.opacity(0.45)
                                        } else {
                                            palette.border_subtle
                                        })
                                        .bg(if enabled {
                                            palette.accent_soft
                                        } else {
                                            palette.bg_canvas
                                        })
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .on_click(move |_, _, cx| {
                                            st_site.update(cx, |s, cx| {
                                                let mut next =
                                                    s.store.config.web_research.clone();
                                                if let Some(pos) = next
                                                    .allowed_web_ai_sites
                                                    .iter()
                                                    .position(|x| x == site)
                                                {
                                                    next.allowed_web_ai_sites.remove(pos);
                                                } else {
                                                    next.allowed_web_ai_sites
                                                        .push(site.to_owned());
                                                }
                                                s.store.save_web_research_settings(next);
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            div()
                                                .w(px(13.0))
                                                .h(px(13.0))
                                                .flex_shrink_0()
                                                .rounded(px(3.0))
                                                .border_1()
                                                .border_color(if enabled {
                                                    palette.accent
                                                } else {
                                                    palette.border
                                                })
                                                .bg(if enabled {
                                                    palette.accent
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(enabled, |box_el| {
                                                    box_el.child(
                                                        Icon::new(LucideIcon::Check)
                                                            .size(px(9.5))
                                                            .text_color(palette.on_accent),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(if enabled {
                                                    gpui_kit::FontWeight::MEDIUM
                                                } else {
                                                    gpui_kit::FontWeight::NORMAL
                                                })
                                                .text_color(if enabled {
                                                    palette.text_primary
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .child(label),
                                        )
                                        .test_support()
                                })),
                        )
                }),
        )
        .test_support()
}

fn labeled_url_field(
    label: &str,
    input: &Entity<InputState>,
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_secondary)
                .child(label.to_owned()),
        )
        .child(with_input_edit_context_menu(
            Input::new(input).small(),
            input,
            app_state,
        ))
}
