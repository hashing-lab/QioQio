use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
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
    keywords: "general appearance theme font language typography 通用 外观 主题 字体 语言",
}];

const RUNTIME_ITEMS: &[SettingsNavEntry] = &[
    SettingsNavEntry {
        tab: SettingsTab::Environment,
        icon: LucideIcon::Activity,
        keywords: "environment check doctor cli binary 环境 自检 诊断 依赖",
    },
    SettingsNavEntry {
        tab: SettingsTab::Modules,
        icon: LucideIcon::Blocks,
        keywords: "modules plugins hot-plug harness m01 m02 m03 m04 m05 m06 m07 m08 m09 m10 m11 m12 m13 scaffold sandbox critic blackboard compressor 模块 插件 热插拔 脚手架 沙箱 盲审 黑板 压缩",
    },
    SettingsNavEntry {
        tab: SettingsTab::Gateway,
        icon: LucideIcon::Shield,
        keywords: "security approval policy sandbox hitl 安全 审批 权限 沙箱",
    },
    SettingsNavEntry {
        tab: SettingsTab::Models,
        icon: LucideIcon::Globe,
        keywords: "network service proxy daemon remote gateway ws 网络 服务 代理 远程 网关",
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

/// Option 1 Settings navigation: reuses the persistent 264px left sidebar with `← Back`,
/// live search filter, and grouped vertical navigation so Settings scales cleanly without
/// horizontal tab wrapping or nested double-sidebar squeezing.
pub(super) fn render_settings_sidebar(
    app_state: &Entity<AppState>,
    settings_search_input: &Entity<InputState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_tab = match store.settings_tab {
        SettingsTab::Appearance => SettingsTab::General,
        other => other,
    };
    let query = store.settings_search_query.trim().to_ascii_lowercase();
    let radii = window_corner_radii(window, cx);
    let unified_top = use_unified_top_titlebar();

    let collapse_tooltip = if cfg!(target_os = "macos") {
        tr(locale, "Hide Sidebar (⌘B)", "隐藏侧边栏 (⌘B)")
    } else {
        tr(locale, "Hide Sidebar (Ctrl+B)", "隐藏侧边栏 (Ctrl+B)")
    };

    let st_back = app_state.clone();
    let st_collapse = app_state.clone();
    let search_in_back = settings_search_input.clone();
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

    let back_tip = if cfg!(target_os = "macos") {
        tr(locale, "Back (⌘[ / Alt+←)", "返回上一页 (⌘[ / Alt+←)")
    } else {
        tr(locale, "Back (Alt+←)", "返回上一页 (Alt+←)")
    };

    let header_left = action_button(
        "rail-mode-Workspace",
        t(locale, UiText::ActionBack),
        ControlTone::Ghost,
        ControlSize::Compact,
        palette,
    )
    .icon(Icon::new(LucideIcon::ArrowLeft))
    .tooltip(back_tip)
    .on_click(move |_, window, cx| {
        search_in_back.update(cx, |i, cx| i.set_value("", window, cx));
        st_back.update(cx, |s, cx| {
            s.store.settings_search_query.clear();
            if s.store.navigate_page_back().is_none() {
                s.store.primary_mode = PrimaryMode::Workspace;
            }
            cx.notify();
        });
    });

    let collapse_btn = icon_button(
        "sb-collapse",
        LucideIcon::PanelLeft,
        ControlSize::Compact,
        palette,
    )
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
                .pb_2p5()
                .gap_2()
                .child(
                    div()
                        .px_1()
                        .text_size(palette.fonts.body)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(settings_mode_title),
                )
                .child(
                    div()
                        .id("settings-nav-search")
                        .w_full()
                        .child(crate::ui::context_menu::with_input_edit_context_menu(
                            Input::new(settings_search_input).small(),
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
                .pb_4()
                .gap_3p5()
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
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child(group_title),
                        )
                        .children(items.into_iter().map(|(tab, icon, label)| {
                            let selected = tab == active_tab;
                            let st_tab = app_state.clone();
                            h_flex()
                                .id(ElementId::Name(
                                    format!("subnav-{settings_mode_title}-{label}").into(),
                                ))
                                .cursor_pointer()
                                .w_full()
                                .min_w_0()
                                .h(px(32.0))
                                .px_2p5()
                                .gap_2p5()
                                .rounded_md()
                                .items_center()
                                .bg(if selected {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| {
                                    if selected {
                                        s
                                    } else {
                                        s.bg(palette.bg_row_hover)
                                    }
                                })
                                .on_click(move |_, _, cx| {
                                    st_tab.update(cx, |s, cx| {
                                        s.store.settings_tab = tab;
                                        if tab == SettingsTab::Environment {
                                            s.refresh_env_self_check(cx);
                                        }
                                        if matches!(
                                            tab,
                                            SettingsTab::Gateway
                                                | SettingsTab::Models
                                                | SettingsTab::StorageToml
                                        ) && s.store.http_client.gateway_config().is_some()
                                        {
                                            s.refresh_gateway_control(cx);
                                        }
                                        cx.notify();
                                    });
                                })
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
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(if selected {
                                            gpui_kit::FontWeight::MEDIUM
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
                        }))
                })),
        )
        .into_any_element()
}
