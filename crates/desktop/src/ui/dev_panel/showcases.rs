//! Modular Developer Panel showcase, overlay, theme, and scenario quick-effect sections.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, Selectable as _, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::section_title;
use crate::domain::{
    CANONICAL_DESKTOP_SCENARIOS, RightDockTab, ThemePreference, normalize_desktop_scenario_id,
    scenario_display_label,
};
use crate::i18n::{LanguagePreference, Locale, tr};
use crate::state::AppState;
use crate::theme::{DesktopPalette, apply_desktop_theme_resolved};
use crate::ui::controls::{ControlSize, ControlTone, action_button};

/// One-click interactive workflow & feature showcases (Multi-Agent Room, Persistent Schedules,
/// Natural-Language Schedule Editor, Inline Screenshots, Sidebar Breathing Dots).
pub(super) fn render_feature_showcases_section(
    app_state: &Entity<AppState>,
    id_prefix: &'static str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_room = app_state.clone();
    let st_room_dm = app_state.clone();
    let st_sched = app_state.clone();
    let st_sched_nl = app_state.clone();
    let st_img = app_state.clone();
    let st_dots = app_state.clone();

    v_flex()
        .gap_1p5()
        .child(section_title(
            tr(
                locale,
                "Interactive feature showcases",
                "核心功能效果演示",
            ),
            palette,
        ))
        .child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-room").into()),
                        tr(locale, "Multi-Agent Room", "多 Agent 群聊协作"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Users))
                    .on_click(move |_, _, cx| {
                        st_room.update(cx, |s, cx| {
                            s.store.load_multi_agent_room_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-room-dm").into()),
                        tr(locale, "Member DM Drawer", "成员私聊抽屉"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        st_room_dm.update(cx, |s, cx| {
                            s.store.open_room_showcase_inspector();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-schedule").into()),
                        tr(locale, "Persistent Schedule", "持久定时与压缩"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::CalendarClock))
                    .on_click(move |_, _, cx| {
                        st_sched.update(cx, |s, cx| {
                            s.store.load_persistent_schedule_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-schedule-nl").into()),
                        tr(locale, "NL Schedule Draft", "自然语言定时草稿"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Sparkles))
                    .on_click(move |_, _, cx| {
                        st_sched_nl.update(cx, |s, cx| {
                            s.store.open_nl_schedule_editor_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-screenshots").into()),
                        tr(locale, "Inline Screenshots", "内联截图与灯箱"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Image))
                    .on_click(move |_, _, cx| {
                        st_img.update(cx, |s, cx| {
                            s.store.inject_inline_screenshot_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-sidebar-dots").into()),
                        tr(locale, "Sidebar Status Dots", "侧边栏呼吸灯全态"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Activity))
                    .on_click(move |_, _, cx| {
                        st_dots.update(cx, |s, cx| {
                            s.store.inject_sidebar_status_variety();
                            cx.notify();
                        });
                    }),
                ),
        )
}

/// One-click triggers for floating desktop modals, overlays, and lightboxes.
pub(super) fn render_modal_effects_section(
    app_state: &Entity<AppState>,
    id_prefix: &'static str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_fb = app_state.clone();
    let st_lb = app_state.clone();
    let st_large = app_state.clone();
    let st_switch = app_state.clone();
    let st_undo = app_state.clone();
    let st_cmd = app_state.clone();
    let st_git = app_state.clone();

    v_flex()
        .gap_1p5()
        .child(section_title(
            tr(locale, "Modals & overlay effects", "弹窗与浮层效果触发"),
            palette,
        ))
        .child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-feedback").into()),
                        tr(locale, "Feedback + Screenshot", "反馈弹窗（带截图）"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        st_fb.update(cx, |s, cx| {
                            s.store.open_feedback_modal_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-lightbox").into()),
                        tr(locale, "Image Lightbox", "纯图灯箱预览"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Image))
                    .on_click(move |_, _, cx| {
                        st_lb.update(cx, |s, cx| {
                            s.store.open_image_lightbox_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-large-import").into()),
                        tr(locale, ">10MB Asset Prompt", ">10MB 资产导入弹窗"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::HardDrive))
                    .on_click(move |_, _, cx| {
                        st_large.update(cx, |s, cx| {
                            s.store.open_large_asset_import_modal_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-agent-switch").into()),
                        tr(locale, "Agent Switch Dialog", "切换 Agent 交接弹窗"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::ArrowLeftRight))
                    .on_click(move |_, _, cx| {
                        st_switch.update(cx, |s, cx| {
                            s.store.open_agent_switch_modal_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-undo-confirm").into()),
                        tr(locale, "Undo Checkpoint Modal", "撤回检查点弹窗"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::RotateCcw))
                    .on_click(move |_, _, cx| {
                        st_undo.update(cx, |s, cx| {
                            s.store.open_undo_confirm_modal_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-cmd-palette").into()),
                        tr(locale, "Command Palette", "命令面板"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Search))
                    .on_click(move |_, _, cx| {
                        st_cmd.update(cx, |s, cx| {
                            s.store.open_quick_search();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-git-modal").into()),
                        tr(locale, "Git Modal", "Git 弹窗"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::GitBranch))
                    .on_click(move |_, _, cx| {
                        st_git.update(cx, |s, cx| {
                            s.store.git_modal_open = true;
                            cx.notify();
                        });
                    }),
                ),
        )
}

/// Instant 4-Theme Swatch Switcher + Language + UI Font Size quick bar for the `Layout` tab.
pub(super) fn render_theme_and_locale_section(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    system_is_dark: bool,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let current_theme = store.config.theme_mode;
    let current_font = store.config.font_size_ui;

    let themes = [
        (ThemePreference::QioQioCream, "cream", "Cream"),
        (ThemePreference::QioQioMidnight, "midnight", "Midnight"),
        (ThemePreference::Light, "light", tr(locale, "Light", "经典白")),
        (ThemePreference::Dark, "night", tr(locale, "Night", "经典黑")),
    ];

    v_flex()
        .gap_2()
        .child(section_title(
            tr(locale, "Theme swatches & typography", "主题配色与界面字号速切"),
            palette,
        ))
        .child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .children(themes.into_iter().map(|(pref, slug, label)| {
                    let preview = DesktopPalette::for_mode(pref);
                    let active = current_theme.resolve(system_is_dark) == pref.resolve(system_is_dark);
                    let st = app_state.clone();
                    h_flex()
                        .id(ElementId::Name(format!("dev-theme-{slug}").into()))
                        .cursor_pointer()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if active {
                            palette.accent_soft
                        } else {
                            palette.bg_surface
                        })
                        .border_1()
                        .border_color(if active {
                            palette.accent
                        } else {
                            palette.border
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            st.update(cx, |s, cx| {
                                s.store.set_theme_mode(pref);
                                cx.notify();
                            });
                            let sys_dark = matches!(
                                window.appearance(),
                                gpui_kit::WindowAppearance::Dark
                                    | gpui_kit::WindowAppearance::VibrantDark
                            );
                            apply_desktop_theme_resolved(pref.resolve(sys_dark), cx);
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    div()
                                        .size(px(10.0))
                                        .rounded_full()
                                        .bg(preview.bg_canvas)
                                        .border_1()
                                        .border_color(preview.border),
                                )
                                .child(
                                    div()
                                        .size(px(10.0))
                                        .rounded_full()
                                        .bg(preview.accent),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(label),
                        )
                        .test_support()
                })),
        )
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .children(
                    [
                        (LanguagePreference::ZhCn, "zh", "中文"),
                        (LanguagePreference::EnUs, "en", "English"),
                    ]
                    .into_iter()
                    .map(|(lang_pref, slug, label)| {
                        let selected = match lang_pref {
                            LanguagePreference::ZhCn => locale == Locale::ZhCn,
                            LanguagePreference::EnUs => locale == Locale::EnUs,
                            LanguagePreference::System => false,
                        };
                        let st = app_state.clone();
                        action_button(
                            ElementId::Name(format!("dev-lang-{slug}").into()),
                            label,
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .selected(selected)
                        .on_click(move |_, _, cx| {
                            st.update(cx, |s, cx| {
                                s.store.set_language(lang_pref);
                                cx.notify();
                            });
                        })
                    }),
                )
                .children([14.0f32, 16.0, 18.0, 20.0].into_iter().map(|sz| {
                    let selected = (current_font - sz).abs() < 0.25;
                    let st = app_state.clone();
                    action_button(
                        ElementId::Name(format!("dev-font-{}", sz as u32).into()),
                        format!("{}px", sz as u32),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .selected(selected)
                    .on_click(move |_, _, cx| {
                        st.update(cx, |s, cx| {
                            s.store.set_ui_font_size(sz);
                            cx.notify();
                        });
                    })
                })),
        )
}

/// Active thread Scenario switcher & Right Dock panel quick-jump bar for the `State` tab.
pub(super) fn render_scenario_and_dock_section(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    locale: Locale,
    active_scenario_id: &str,
) -> impl IntoElement {
    let active_norm = normalize_desktop_scenario_id(active_scenario_id);
    let st_dots = app_state.clone();

    v_flex()
        .gap_2p5()
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(locale, "Active scenario profile", "当前对话场景配置"),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(CANONICAL_DESKTOP_SCENARIOS.iter().copied().map(|sc| {
                            let selected = active_norm == sc;
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("dev-sc-{sc}").into()),
                                scenario_display_label(sc, locale),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(selected)
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_thread_scenario(sc);
                                    cx.notify();
                                });
                            })
                        })),
                ),
        )
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(locale, "Quick effects & dock jump", "快捷视觉效果与右侧面板"),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            action_button(
                                "dev-state-sidebar-dots",
                                tr(locale, "Light up sidebar dots", "点亮侧边栏呼吸灯"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Activity))
                            .on_click(move |_, _, cx| {
                                st_dots.update(cx, |s, cx| {
                                    s.store.inject_sidebar_status_variety();
                                    cx.notify();
                                });
                            }),
                        )
                        .children(
                            [
                                (RightDockTab::Diff, "diff", tr(locale, "Diff", "变更")),
                                (RightDockTab::Files, "files", tr(locale, "Files", "文件")),
                                (
                                    RightDockTab::Blackboard,
                                    "blackboard",
                                    tr(locale, "Blackboard", "黑板"),
                                ),
                                (
                                    RightDockTab::Research,
                                    "research",
                                    tr(locale, "Research", "研究"),
                                ),
                                (
                                    RightDockTab::SessionTree,
                                    "session-tree",
                                    tr(locale, "Tree", "会话树"),
                                ),
                            ]
                            .into_iter()
                            .map(|(tab, slug, label)| {
                                let st = app_state.clone();
                                action_button(
                                    ElementId::Name(format!("dev-jump-dock-{slug}").into()),
                                    label,
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.open_right_dock_tab(tab);
                                        cx.notify();
                                    });
                                })
                            }),
                        ),
                ),
        )
}
