use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{ButtonRounded};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, div, px,
};

use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

struct SettingsNavEntry {
    tab: SettingsTab,
    icon: LucideIcon,
    keywords: &'static str,
}

struct SettingsNavGroup {
    title_en: &'static str,
    title_zh: &'static str,
    items: &'static [SettingsNavEntry],
}

const PREF_ITEMS: &[SettingsNavEntry] = &[SettingsNavEntry {
    tab: SettingsTab::General,
    icon: LucideIcon::SlidersHorizontal,
    keywords: "general appearance theme font language typography web viewer browser cdp wkwebview incognito cache 通用 外观 主题 字体 语言 网页 浏览器 无痕 缓存",
}];

const CAPABILITY_ITEMS: &[SettingsNavEntry] = &[
    SettingsNavEntry {
        tab: SettingsTab::ModelProviders,
        icon: LucideIcon::Layers,
        keywords: "models providers api key routing usage cost openai anthropic claude gemini deepseek ollama token 模型 供应商 密钥 路由 用量 费用",
    },
    SettingsNavEntry {
        tab: SettingsTab::Skills,
        icon: LucideIcon::Sparkles,
        keywords: "skill skills skill.md playbook local workspace gateway $skill 技能 剧本 提示词 本地 网关",
    },
    SettingsNavEntry {
        tab: SettingsTab::Mcp,
        icon: LucideIcon::Puzzle,
        keywords: "mcp server servers model context protocol stdio sse http tools 服务器 协议 工具",
    },
    SettingsNavEntry {
        tab: SettingsTab::Extensions,
        icon: LucideIcon::Blocks,
        keywords: "extensions integrations agents acp claude codex browser endpoints bypass 扩展 智能体 浏览器 端点 旁路",
    },
    SettingsNavEntry {
        tab: SettingsTab::Modules,
        icon: LucideIcon::Cpu,
        keywords: "modules plugins hot-plug harness m01 m02 m03 m04 m05 m06 m07 m08 m09 m10 m11 m12 m13 m14 m15 m16 scaffold sandbox critic blackboard compressor frontier fact facts cloud asset assets graph topology 模块 插件 热插拔 脚手架 沙箱 盲审 黑板 压缩 事实云 资产 拓扑",
    },
];

const RUNTIME_ITEMS: &[SettingsNavEntry] = &[
    SettingsNavEntry {
        tab: SettingsTab::Environment,
        icon: LucideIcon::Activity,
        keywords: "environment check doctor cli binary 环境 自检 诊断 依赖",
    },
    SettingsNavEntry {
        tab: SettingsTab::Gateway,
        icon: LucideIcon::Shield,
        keywords: "security approval policy sandbox hitl scenario scenarios cyber shell read write network permissions 安全 审批 权限 沙箱 场景 安全研究 终端 写入 读取 联网",
    },
    SettingsNavEntry {
        tab: SettingsTab::Models,
        icon: LucideIcon::Globe,
        keywords: "network service proxy daemon remote ssh gateway ws mobile browser hub pwa pairing 网络 服务 代理 远程 网关 手机 浏览器 配对",
    },
];

const WORKSPACE_ITEMS: &[SettingsNavEntry] = &[SettingsNavEntry {
    tab: SettingsTab::GitWorktrees,
    icon: LucideIcon::GitBranch,
    keywords: "workspace project git worktree branch routing 工作区 项目 分支 路由",
}];

const SYSTEM_ITEMS: &[SettingsNavEntry] = &[
    SettingsNavEntry {
        tab: SettingsTab::StorageToml,
        icon: LucideIcon::Terminal,
        keywords: "advanced diagnostics toml sqlite storage logs 高级 诊断 配置 存储 日志",
    },
    SettingsNavEntry {
        tab: SettingsTab::About,
        icon: LucideIcon::Info,
        keywords: "about version package platform 关于 版本 平台",
    },
];

const SETTINGS_GROUPS: &[SettingsNavGroup] = &[
    SettingsNavGroup {
        title_en: "Preferences",
        title_zh: "偏好",
        items: PREF_ITEMS,
    },
    SettingsNavGroup {
        title_en: "Capabilities",
        title_zh: "能力",
        items: CAPABILITY_ITEMS,
    },
    SettingsNavGroup {
        title_en: "Runtime",
        title_zh: "运行",
        items: RUNTIME_ITEMS,
    },
    SettingsNavGroup {
        title_en: "Workspace",
        title_zh: "工作区",
        items: WORKSPACE_ITEMS,
    },
    SettingsNavGroup {
        title_en: "System",
        title_zh: "系统",
        items: SYSTEM_ITEMS,
    },
];

/// Reused 264px left sidebar for unified Settings (Preferences, Capabilities [Models / Skill /
/// MCP / Extensions / Modules], Runtime, Workspace, System) with `← Back`, live search, active
/// accent bar, and restrained live status indicators.
fn sidebar_count_pill(count: usize, selected: bool, palette: &DesktopPalette) -> AnyElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.0))
        .rounded_full()
        .bg(if selected {
            palette.accent_soft
        } else {
            palette.bg_surface
        })
        .text_size(palette.fonts.micro)
        .text_color(if selected {
            palette.accent
        } else {
            palette.text_muted
        })
        .child(count.to_string())
        .into_any_element()
}

pub(super) fn render_settings_sidebar(
    app_state: &Entity<AppState>,
    settings_search_input: &Entity<InputState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_tab = match store.primary_mode {
        PrimaryMode::Resources => SettingsTab::ModelProviders,
        PrimaryMode::Integrations => SettingsTab::Extensions,
        _ => match store.settings_tab {
            SettingsTab::Appearance => SettingsTab::General,
            other => other,
        },
    };
    let query = store.settings_search_query.trim().to_ascii_lowercase();
    let provider_count = store.live_providers.iter().filter(|p| p.enabled).count();
    let skill_count = store
        .capabilities_ui
        .skills
        .len()
        .max(store.local_skills.len())
        + store
            .live_capabilities
            .as_ref()
            .map_or(0, |c| c.skills.len());
    let mcp_count = store.capabilities_ui.mcp_catalog.servers.len()
        + store
            .live_capabilities
            .as_ref()
            .map_or(0, |c| c.mcp_servers.len());
    let env_blocking = store
        .env_check_report
        .as_ref()
        .map_or(0, crate::infra::env_check::EnvCheckReport::blocking_count);
    let env_warnings = store
        .env_check_report
        .as_ref()
        .map_or(0, crate::infra::env_check::EnvCheckReport::warning_count);
    let remote_hub_live = store.desktop_remote_hub.is_some();
    let radii = window_corner_radii(window, cx);
    let unified_top = use_unified_top_titlebar();

    let collapse_tooltip = tr(locale, "Hide Sidebar", "隐藏侧边栏");

    let st_back = app_state.clone();
    let st_collapse = app_state.clone();
    let settings_mode_title = t(locale, UiText::ModeSettings);

    struct MatchedGroup {
        title: &'static str,
        items: Vec<(SettingsTab, LucideIcon, &'static str)>,
    }

    let mut matched_groups: Vec<MatchedGroup> = Vec::new();
    for group in SETTINGS_GROUPS {
        let mut items = Vec::new();
        for entry in group.items {
            let label = entry.tab.label_for(locale);
            let matches = query.is_empty()
                || label.to_ascii_lowercase().contains(&query)
                || entry.keywords.to_ascii_lowercase().contains(&query);
            if matches {
                items.push((entry.tab, entry.icon, label));
            }
        }
        if !items.is_empty() {
            let title = match locale {
                Locale::EnUs => group.title_en,
                Locale::ZhCn => group.title_zh,
            };
            matched_groups.push(MatchedGroup { title, items });
        }
    }

    let header_left = action_button(
        "rail-mode-Workspace",
        t(locale, UiText::ActionBack),
        ControlTone::Ghost,
        ControlSize::Large,
        palette,
    )
    .min_w(px(84.0))
    .icon(Icon::new(LucideIcon::ArrowLeft).size(palette.controls.icon_md))
    .on_click(move |_, _, cx| {
        st_back.update(cx, |s, cx| {
            let leaving_models = s.store.primary_mode == PrimaryMode::Resources
                || (s.store.primary_mode == PrimaryMode::Settings
                    && s.store.settings_tab == SettingsTab::ModelProviders);
            if s.store.navigate_page_back().is_none() {
                s.store.primary_mode = PrimaryMode::Workspace;
            }
            if leaving_models && s.store.http_client.gateway_config().is_some() {
                s.refresh_gateway_providers(cx);
            }
            cx.notify();
        });
    });

    let collapse_btn = icon_button(
        "sb-collapse",
        LucideIcon::PanelLeft,
        ControlSize::Default,
        palette,
    )
    .accessibility_label(collapse_tooltip)
    .tooltip(collapse_tooltip)
    .on_click(move |_, _, cx| {
        st_collapse.update(cx, |s, cx| {
            s.store.sidebar_open = false;
            cx.notify();
        });
    });

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(palette.bg_sidebar)
        .when(!unified_top, |this| this.rounded_tl(radii.top_left))
        .border_r_1()
        .border_color(palette.border_subtle)
        .child(if unified_top {
            h_flex()
                .h(px(44.0))
                .w_full()
                .px_3p5()
                .items_center()
                .justify_between()
                .child(header_left)
                .child(collapse_btn)
                .into_any_element()
        } else {
            WindowDragHeader::new("sidebar-top-drag")
                .h(px(48.0))
                .w_full()
                .flex()
                .flex_row()
                .px_3p5()
                .items_center()
                .justify_between()
                .child(header_left)
                .child(collapse_btn)
                .into_any_element()
        })
        .child(
            v_flex()
                .px_3()
                .pt_1()
                .pb_3()
                .gap_2p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    div()
                        .px_1()
                        .text_size(palette.fonts.lg)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(settings_mode_title),
                )
                .child(
                    div()
                        .id("settings-nav-search")
                        .w_full()
                        .child(crate::ui::context_menu::with_input_edit_context_menu(
                            Input::new(settings_search_input).small().cleanable(true),
                            settings_search_input,
                            app_state,
                        ))
                        .test_support(),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_3()
                .pt_3()
                .pb_4()
                .gap_3()
                .overflow_y_scrollbar()
                .id("settings-nav-scroll")
                .when(matched_groups.is_empty(), |col| {
                    col.child(
                        div()
                            .px_2p5()
                            .py_2()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No matching settings",
                                "未找到匹配的设置项",
                            )),
                    )
                })
                .children(matched_groups.into_iter().map(|group| {
                    let group_title = group.title;
                    let items = group.items;
                    v_flex()
                        .w_full()
                        .gap_0p5()
                        .child(
                            div()
                                .px_2p5()
                                .py_1()
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child(group_title),
                        )
                        .children(items.into_iter().map(|(tab, icon, label)| {
                            let selected = tab == active_tab;
                            let st_tab = app_state.clone();
                            let trailing_badge: Option<AnyElement> = match tab {
                                SettingsTab::ModelProviders if provider_count > 0 => {
                                    Some(sidebar_count_pill(provider_count, selected, palette))
                                }
                                SettingsTab::Skills if skill_count > 0 => {
                                    Some(sidebar_count_pill(skill_count, selected, palette))
                                }
                                SettingsTab::Mcp if mcp_count > 0 => {
                                    Some(sidebar_count_pill(mcp_count, selected, palette))
                                }
                                SettingsTab::Environment if env_blocking > 0 || env_warnings > 0 => {
                                    Some(
                                        div()
                                            .flex_shrink_0()
                                            .size(px(6.5))
                                            .rounded_full()
                                            .bg(if env_blocking > 0 {
                                                palette.danger
                                            } else {
                                                palette.warning
                                            })
                                            .into_any_element(),
                                    )
                                }
                                SettingsTab::Models if remote_hub_live => Some(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(6.5))
                                        .rounded_full()
                                        .bg(palette.success)
                                        .into_any_element(),
                                ),
                                _ => None,
                            };

                            crate::ui::controls::control_button(ElementId::Name(
                                format!("subnav-{settings_mode_title}-{label}").into(),
                            ), crate::ui::controls::ControlTone::Ghost, crate::ui::controls::ControlSize::Default, palette)
                                .selected(selected)
                                .accessibility_label(label)
                                .rounded(ButtonRounded::Size(palette.controls.radius_md))
                                .w_full()
                                .min_w_0()
                                .h(px(34.0).max(palette.controls.default_h))
                                .px_2p5()
                                .when(selected, |button| button.bg(palette.bg_row_active))
                                .on_click(move |_, _, cx| {
                                    st_tab.update(cx, |s, cx| {
                                        s.store.primary_mode = PrimaryMode::Settings;
                                        s.store.settings_tab = tab;
                                        match tab {
                                            SettingsTab::ModelProviders => {
                                                s.scan_local_credentials(cx);
                                                if s.store.http_client.gateway_config().is_some() {
                                                    s.refresh_gateway_providers(cx);
                                                    s.refresh_gateway_control(cx);
                                                }
                                            }
                                            SettingsTab::Skills => {
                                                s.store.refresh_local_skills();
                                                if s.store.http_client.gateway_config().is_some() {
                                                    s.refresh_gateway_integrations(cx);
                                                }
                                            }
                                            SettingsTab::Mcp | SettingsTab::Extensions
                                                if s.store.http_client.gateway_config().is_some() =>
                                            {
                                                s.refresh_gateway_integrations(cx);
                                            }
                                            SettingsTab::Environment => {
                                                s.refresh_env_self_check(cx);
                                            }
                                            SettingsTab::Gateway
                                            | SettingsTab::Models
                                            | SettingsTab::StorageToml
                                                if s.store.http_client.gateway_config().is_some() =>
                                            {
                                                s.refresh_gateway_control(cx);
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .w(px(3.0))
                                                .h(px(14.0))
                                                .rounded_full()
                                                .bg(if selected {
                                                    palette.accent
                                                } else {
                                                    gpui_kit::transparent_black()
                                                }),
                                        )
                                        .child(
                                            Icon::new(icon)
                                                .size(palette.icon(15.0))
                                                .text_color(if selected {
                                                    palette.accent
                                                } else {
                                                    palette.text_muted
                                                }),
                                        )
                                        .child(
                                            inline_label(label, palette.fonts.body, palette)
                                                .min_w_0()
                                                .truncate()
                                                .font_weight(if selected {
                                                    gpui_kit::FontWeight::MEDIUM
                                                } else {
                                                    gpui_kit::FontWeight::NORMAL
                                                })
                                                .text_color(if selected {
                                                    palette.text_primary
                                                } else {
                                                    palette.text_secondary
                                                }),
                                        ),
                                )
                                .when_some(trailing_badge, gpui_kit::ParentElement::child)
                        }))
                })),
        )
        .into_any_element()
}
