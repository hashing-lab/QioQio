use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, TitleBar, h_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{RightDockTab, SummaryPanelMode};
use crate::i18n::{UiText, t, tr};
use crate::state::{AppState, PrimaryMode};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_brand_wordmark;
use crate::ui::context_menu::open_context_menu;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};
use crate::ui::motion;
use crate::ui::sidebar::project_folder_icon;
use crate::ui::summary_panel::build_summary_context_menu;
use crate::ui::window_drag::use_unified_top_titlebar;

/// Workspace location on the left; explicit actions and panel toggles on the right.
pub fn render_chat_header(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let primary_mode = store.primary_mode;
    let runtime_updating = store.runtime_consistency_silent_upgrading;
    let scenario = store.active_thread()
        .and_then(|thread| thread.scenario_id.as_deref())
        .filter(|id| *id != crate::domain::DEFAULT_DESKTOP_SCENARIO_ID)
        .map(|id| crate::domain::scenario_short_badge(id, store.active_locale()));
    let sidebar_open = store.sidebar_open;
    let in_child = store.active_child().is_some();
    let has_page_back = in_child || !store.page_nav_stack.is_empty();
    // The schedule editor already has a labeled parent-page action in its content.
    let schedule_editor_has_parent_action = primary_mode == PrimaryMode::Schedules
        && store.schedule_page == crate::state::app_state::SchedulePage::Editor;
    let can_back = store.can_navigate_back() || has_page_back;
    let can_fwd = store.can_navigate_forward();
    let unified_top = use_unified_top_titlebar();
    let viewport_w = f32::from(window.viewport_size().width);
    let win_insets = window_paddings(window);
    let content_w = viewport_w - f32::from(win_insets.left) - f32::from(win_insets.right);
    let left_chrome_w = if unified_top {
        0.0
    } else if sidebar_open {
        264.0
    } else {
        0.0
    };
    let window_controls_reserve = if cfg!(target_os = "macos") {
        if window.is_fullscreen() { 24.0 } else { 88.0 }
    } else {
        // 12px left TitleBar inset + up to 3 * 34px Linux/Windows caption buttons
        114.0
    };
    let approx_bar_w = (content_w - left_chrome_w - window_controls_reserve).max(260.0);
    let sb_toggle_tip = if sidebar_open {
        tr(locale, "Hide Sidebar", "隐藏侧边栏")
    } else {
        tr(locale, "Show Sidebar", "显示侧边栏")
    };
    let term_tip = t(locale, UiText::HeaderTerminal);

    let right_dock_open = store.right_dock_open;
    let right_dock_tip = if right_dock_open {
        tr(locale, "Hide Right Sidebar", "隐藏右侧栏")
    } else {
        tr(locale, "Show Right Sidebar", "显示右侧栏")
    };
    let terminal_open = store.terminal_open;
    let summary_mode = store.config.summary_panel_mode;
    let summary_sections = store.config.summary_sections;
    let summary_visible = summary_mode.is_visible();
    let summary_has_badge = store
        .active_thread()
        .is_some_and(|t| t.status.is_active_work())
        || store.scheduled_tasks.iter().any(|s| s.enabled);
    let summary_tip = tr(locale, "Summary Panel · right-click for modes", "摘要面板 · 右键切换模式");
    let pending_approvals = store.pending_approvals_count();
    let approvals_open = store.approvals_drawer_open;
    let in_settings_shell = matches!(
        primary_mode,
        PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations
    );
    let root_crumb_label = if in_settings_shell {
        t(locale, UiText::ModeSettings)
    } else {
        primary_mode.label_for(locale)
    };
    let sub_title: Option<String> = match primary_mode {
        PrimaryMode::Workspace | PrimaryMode::Schedules => None,
        PrimaryMode::Resources => Some(format!(
            "{} / {}",
            t(locale, UiText::SidebarNavProviders),
            store.resources_tab.label_for(locale)
        )),
        PrimaryMode::Integrations => Some(format!(
            "{} / {}",
            t(locale, UiText::SidebarNavAgents),
            store.integrations_tab.label_for(locale)
        )),
        PrimaryMode::Settings => Some(match store.settings_tab {
            crate::state::SettingsTab::ModelProviders => format!(
                "{} / {}",
                t(locale, UiText::SidebarNavProviders),
                store.resources_tab.label_for(locale)
            ),
            crate::state::SettingsTab::Extensions => format!(
                "{} / {}",
                t(locale, UiText::SidebarNavAgents),
                store.integrations_tab.label_for(locale)
            ),
            other => other.label_for(locale).to_owned(),
        }),
        PrimaryMode::CallTrace => store.trace_inspector.as_ref().map(|tr_state| {
            store
                .threads
                .iter()
                .find(|th| th.id == tr_state.thread_id)
                .map(|th| th.display_title(locale).to_owned())
                .unwrap_or_else(|| tr_state.thread_id.clone())
        }),
    };

    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "No Project", "无项目").to_owned());
    let thread_title = store
        .active_thread()
        .map(|th| th.display_title(locale).to_owned())
        .unwrap_or_else(|| t(locale, UiText::HeaderNewThread).to_owned());

    let st_sb = app_state.clone();
    let st_page_back = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new_in_proj = app_state.clone();
    let new_thread_tip = t(locale, UiText::HeaderNewThread);
    let st_appr = app_state.clone();
    let st_summary = app_state.clone();
    let st_summary_ctx = app_state.clone();
    let st_term = app_state.clone();
    let st_right_dock = app_state.clone();
    let st_brand_ws = app_state.clone();

    TitleBar::new()
        .h(px(48.0))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .bg(palette.bg_titlebar)
        .when(
            !unified_top && sidebar_open,
            |this| this.rounded_tl(px(0.0)),
        )
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            // `gpui-component`'s inner `#bar` lacks `min_w_0()`, so placing the header row
            // inside an `absolute().inset_0()` child of a `flex_1().min_w_0().relative()` slot
            // prevents long breadcrumbs/titles from expanding `#bar` and clipping `WindowControls`
            // (minimize / maximize / close) on Linux CSD or narrow/resized-sidebar layouts.
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .min_w_0()
                        .overflow_hidden()
                        .px_3()
                        .pr_2()
                        .items_center()
                        .justify_between()
                        .gap_2()
                // Left: Sidebar open toggle (when collapsed) + `[Folder] Project / Thread`
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(unified_top, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-brand-wordmark")
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .items_center()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_brand_ws.update(cx, |s, cx| {
                                            s.store.primary_mode = PrimaryMode::Workspace;
                                            cx.notify();
                                        });
                                    })
                                    .child(render_brand_wordmark(px(19.0), palette))
                                    .test_support(),
                            )
                            .when(primary_mode == PrimaryMode::Workspace, |row| {
                                row.child(
                                    h_flex()
                                        .id("hdr-toggle-sb")
                                        .cursor_pointer()
                                        .size(px(26.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_sb.update(cx, |s, cx| {
                                                s.store.sidebar_open = !s.store.sidebar_open;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::PanelLeft)
                                                .size(palette.icon(15.0))
                                                .text_color(palette.text_secondary),
                                        )
                                        .test_support(),
                                )
                                .when(!in_child, |row| row.child(
                                    h_flex()
                                        .id("hdr-nav-back")
                                        .cursor_pointer()
                                        .size(px(24.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .when(can_back, |s| s.hover(|h| h.bg(palette.bg_row_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_back.update(cx, |s, cx| {
                                                s.store.navigate_back();
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::ArrowLeft)
                                                .size(palette.icon(14.0))
                                                .text_color(if can_back {
                                                    palette.text_secondary
                                                } else {
                                                    palette.text_muted.opacity(0.4)
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .id("hdr-nav-fwd")
                                        .cursor_pointer()
                                        .size(px(24.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .when(can_fwd, |s| s.hover(|h| h.bg(palette.bg_row_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_fwd.update(cx, |s, cx| {
                                                s.store.navigate_forward();
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(14.0))
                                                .text_color(if can_fwd {
                                                    palette.text_secondary
                                                } else {
                                                    palette.text_muted.opacity(0.4)
                                                }),
                                        ),
                                ))
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(1.0))
                                    .h(px(14.0))
                                    .bg(palette.border_subtle),
                            )
                        })
                        .when(
                            !unified_top && !sidebar_open,
                            |this| {
                                let st_sb_open = app_state.clone();
                                this.child(
                                    icon_button(
                                        "hdr-open-sb",
                                        LucideIcon::PanelLeft,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(sb_toggle_tip)
                                    .on_click(move |_, _, cx| {
                                        st_sb_open.update(cx, |s, cx| {
                                            s.store.sidebar_open = true;
                                            cx.notify();
                                        });
                                    }),
                                )
                            },
                        )
                        .when(
                            has_page_back
                                && !schedule_editor_has_parent_action
                                && !(in_settings_shell && sidebar_open),
                            |this| {
                            let st_pb = st_page_back.clone();
                            let back_tip = if in_child { tr(locale, "Back to parent", "返回主会话") } else { t(locale, UiText::ActionBack) };
                            this.child(
                                action_button(
                                    "hdr-page-back",
                                    back_tip,
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ArrowLeft))
                                .tooltip(back_tip)
                                .on_click(move |_, _, cx| {
                                    st_pb.update(cx, |s, cx| {
                                        let leaving_resources = s.store.primary_mode
                                            == PrimaryMode::Resources
                                            || (s.store.primary_mode == PrimaryMode::Settings
                                                && s.store.settings_tab
                                                    == crate::state::SettingsTab::ModelProviders);
                                        if in_child {
                                            s.store.children.selected = None;
                                        } else {
                                            s.store.navigate_page_back();
                                        }
                                        if leaving_resources
                                            && s.store.http_client.gateway_config().is_some()
                                        {
                                            s.refresh_gateway_providers(cx);
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(1.0))
                                    .h(px(14.0))
                                    .bg(palette.border_subtle),
                            )
                        })
                        .when(primary_mode == PrimaryMode::Workspace, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-project-crumb")
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1()
                                    .py_0p5()
                                    .test_support()
                                    .child(project_folder_icon(false, palette))
                                    .child(
                                        inline_label(project_name.clone(), palette.fonts.sm, palette)
                                            .min_w_0()
                                            .max_w(px(if approx_bar_w < 680.0 { 110.0 } else { 176.0 }))
                                            .truncate()
                                            .text_color(palette.text_muted),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                inline_label(thread_title.clone(), palette.fonts.sm, palette)
                                    .flex_1()
                                    .min_w(px(72.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate(),
                            )
                            .when_some(scenario, |crumb, label| {
                                crumb.child(div().id("hdr-session-scenario").flex_shrink_0().test_support()
                                    .child(inline_label(label, palette.fonts.xs, palette)
                                        .text_color(palette.text_secondary)))
                            })
                        })
                        .when_some(sub_title, |this, sub| {
                            this.child(
                                inline_label(root_crumb_label, palette.fonts.sm, palette)
                                    .flex_shrink_0()
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                inline_label(sub, palette.fonts.sm, palette)
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary),
                            )
                        }),
                )
                // Actions stay distinct from the breadcrumb even when the sidebar is closed.
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .when(runtime_updating, |actions| {
                            let description = tr(locale, "Updating components…", "正在更新组件…");
                            actions.child(
                                h_flex().id("hdr-runtime-updating").items_center().gap_1().px_1()
                                    .text_color(palette.text_secondary)
                                    .tooltip(move |window, cx| Tooltip::new(description).build(window, cx))
                                    .child(Icon::new(LucideIcon::RefreshCw).size(palette.controls.icon_sm))
                                    .when(approx_bar_w >= 780.0, |this| {
                                        this.child(inline_label(description, palette.fonts.xs, palette))
                                    })
                                    .test_support(),
                            )
                        })
                        .when(pending_approvals > 0 || approvals_open, |row| {
                            row.child(
                                h_flex()
                                    .id("hdr-approvals-btn")
                                    .cursor_pointer()
                                    .h(px(26.0))
                                    .px_2()
                                    .gap_1()
                                    .items_center()
                                    .rounded_md()
                                    .bg(if approvals_open {
                                        palette.warning_soft
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_appr.update(cx, |s, cx| {
                                            s.store.approvals_drawer_open =
                                                !s.store.approvals_drawer_open;
                                            cx.notify();
                                        });
                                    })
                                    .child(motion::animate_pulse(
                                        Icon::new(LucideIcon::Bell)
                                            .size(palette.icon(13.5))
                                            .text_color(palette.warning),
                                        "anim-hdr-approvals-bell",
                                        0.45,
                                        1200,
                                    ))
                                    .when(pending_approvals > 0, |this| {
                                        this.child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.warning)
                                                .child(pending_approvals.to_string()),
                                        )
                                    })
                                    .test_support(),
                            )
                        })
                        .when(primary_mode == PrimaryMode::Workspace && !sidebar_open && !in_child, |row| {
                            row.child(
                                icon_button(
                                    "hdr-new-thread",
                                    LucideIcon::SquarePen,
                                    ControlSize::Compact,
                                    palette,
                                )
                                    .accessibility_label(t(locale, UiText::HeaderNewThread))
                                    .tooltip(new_thread_tip)
                                    .on_click(move |_, _, cx| {
                                        st_new_in_proj.update(cx, |s, cx| {
                                            s.store.create_thread(None, None);
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                        .when(primary_mode == PrimaryMode::Workspace && !in_child, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-toggle-summary")
                                    .relative()
                                    .cursor_pointer()
                                    .size(px(28.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .bg(if summary_visible {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(summary_tip).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        let menu = build_summary_context_menu(
                                            &st_summary_ctx,
                                            summary_mode,
                                            summary_sections,
                                            locale,
                                        );
                                        open_context_menu(
                                            &st_summary_ctx,
                                            ev.position,
                                            menu,
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_summary.update(cx, |s, cx| {
                                            s.store.toggle_summary_panel_visibility();
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::ListTodo)
                                            .size(palette.icon(14.5))
                                            .text_color(if summary_mode == SummaryPanelMode::Expanded {
                                                palette.text_primary
                                            } else if summary_mode == SummaryPanelMode::Pill {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .when(summary_has_badge, |btn| {
                                        btn.child(
                                            div()
                                                .absolute()
                                                .top(px(4.0))
                                                .right(px(4.0))
                                                .size(px(5.0))
                                                .rounded_full()
                                                .bg(palette.accent),
                                        )
                                    })
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id("hdr-term")
                                    .cursor_pointer()
                                    .size(px(28.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .bg(if terminal_open {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(term_tip).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_term.update(cx, |s, cx| {
                                            s.store.toggle_terminal_drawer();
                                            if s.store.terminal_open {
                                                s.ensure_active_terminal_pty(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::PanelBottom)
                                            .size(palette.icon(14.5))
                                            .text_color(if terminal_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id("hdr-toggle-right-dock")
                                    .cursor_pointer()
                                    .size(px(28.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .bg(if right_dock_open {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(right_dock_tip).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_right_dock.update(cx, |s, cx| {
                                            s.store.right_dock_open = !s.store.right_dock_open;
                                            s.store.diff_review_expanded = false;
                                            s.store.blackboard_expanded = false;
                                            if s.store.right_dock_open {
                                                if s.store.right_dock_tab == RightDockTab::DevPanel
                                                    && !s.store.is_dev_mode()
                                                {
                                                    s.store.right_dock_tab = RightDockTab::Files;
                                                }
                                                if s.store.right_dock_tab
                                                    == RightDockTab::Blackboard
                                                {
                                                    s.store.blackboard_ui.clear_unread();
                                                    s.store.blackboard_ui.invalidate();
                                                }
                                                if matches!(
                                                    s.store.right_dock_tab,
                                                    RightDockTab::Files | RightDockTab::Diff
                                                ) {
                                                    s.refresh_live_git_diff(cx);
                                                }
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::PanelRight)
                                            .size(palette.icon(14.5))
                                            .text_color(if right_dock_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .test_support(),
                            )
                        }),
                        ),
                ),
        )
}
