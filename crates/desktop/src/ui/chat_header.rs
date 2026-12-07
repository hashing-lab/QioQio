use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, TitleBar, h_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};

use crate::domain::RightDockTab;
use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{AppState, PrimaryMode};
use crate::theme::T3Palette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::motion;
use crate::ui::rail::brand_logo_path;
use crate::ui::sidebar::project_folder_icon;
use crate::ui::window_drag::use_unified_top_titlebar;

/// Minimalist 44px Orca-inspired top TitleBar:
/// Left: `[Folder] Project / Thread` + muted branch badge
/// Right: 4 quiet engineering panel toggles (`Files`, `Diff`, `Terminal`, `Right Sidebar`) + conditional pending HITL indicator
pub fn render_chat_header(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let primary_mode = store.primary_mode;
    let sidebar_open = store.sidebar_open;
    let has_page_back = !store.page_nav_stack.is_empty();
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
    let mod_key = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    let sb_toggle_tip = if sidebar_open {
        match locale {
            Locale::EnUs => format!("Hide Sidebar ({mod_key}B)"),
            Locale::ZhCn => format!("隐藏侧边栏 ({mod_key}B)"),
        }
    } else {
        match locale {
            Locale::EnUs => format!("Show Sidebar ({mod_key}B)"),
            Locale::ZhCn => format!("显示侧边栏 ({mod_key}B)"),
        }
    };
    let files_tip = t(locale, UiText::HeaderFiles);
    let diff_tip = format!("{} ({mod_key}D)", t(locale, UiText::HeaderDiff));
    let term_tip = format!("{} ({mod_key}J)", t(locale, UiText::HeaderTerminal));

    let right_dock_open = store.right_dock_open;
    let right_dock_tip = if right_dock_open {
        tr(locale, "Hide Right Sidebar", "隐藏右侧栏")
    } else {
        tr(locale, "Show Right Sidebar", "显示右侧栏")
    };
    let files_open = right_dock_open && store.right_dock_tab == RightDockTab::Files;
    let diff_open = right_dock_open && store.right_dock_tab == RightDockTab::Diff;
    let terminal_open = store.terminal_open;
    let pending_approvals = store.pending_approvals_count();
    let approvals_open = store.approvals_drawer_open;
    let sub_title = match primary_mode {
        PrimaryMode::Workspace => None,
        PrimaryMode::Resources => Some(store.resources_tab.label_for(locale)),
        PrimaryMode::Integrations => Some(store.integrations_tab.label_for(locale)),
        PrimaryMode::Settings => Some(store.settings_tab.label_for(locale)),
    };

    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "qioqio-harness".into());
    let (thread_title, branch_label, diff_add, diff_del) = store
        .active_thread()
        .map(|th| {
            (
                th.title.clone(),
                th.workspace_strategy.short_badge_for(locale),
                th.diff_added,
                th.diff_removed,
            )
        })
        .unwrap_or_else(|| {
            (
                t(locale, UiText::HeaderNewThread).to_owned(),
                tr(locale, "local", "本地").to_owned(),
                0,
                0,
            )
        });

    let st_sb = app_state.clone();
    let st_page_back = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new_in_proj = app_state.clone();
    let st_git = app_state.clone();
    let st_appr = app_state.clone();
    let st_files = app_state.clone();
    let st_diff = app_state.clone();
    let st_term = app_state.clone();
    let st_right_dock = app_state.clone();
    let logo_path = brand_logo_path();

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
                // Left: Sidebar open toggle (when collapsed) + `[Folder] Project / Thread` + branch badge
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(unified_top, |this| {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(img(logo_path.clone()).size(px(22.0))),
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
                                .child(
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
                                )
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
                                    .tooltip(sb_toggle_tip.clone())
                                    .on_click(move |_, _, cx| {
                                        st_sb_open.update(cx, |s, cx| {
                                            s.store.sidebar_open = true;
                                            cx.notify();
                                        });
                                    }),
                                )
                            },
                        )
                        .when(has_page_back, |this| {
                            let st_pb = st_page_back.clone();
                            let back_tip = if cfg!(target_os = "macos") {
                                tr(locale, "Back (⌘[ / Alt+←)", "返回上一页 (⌘[ / Alt+←)")
                            } else {
                                tr(locale, "Back (Alt+←)", "返回上一页 (Alt+←)")
                            };
                            this.child(
                                action_button(
                                    "hdr-page-back",
                                    t(locale, UiText::ActionBack),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ArrowLeft))
                                .tooltip(back_tip)
                                .on_click(move |_, _, cx| {
                                    st_pb.update(cx, |s, cx| {
                                        let leaving_resources =
                                            s.store.primary_mode == PrimaryMode::Resources;
                                        s.store.navigate_page_back();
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
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_new_in_proj.update(cx, |s, cx| {
                                            s.store.create_thread(None, None);
                                            cx.notify();
                                        });
                                    })
                                    .child(project_folder_icon(false, palette))
                                    .child(
                                        div()
                                            .when(approx_bar_w < 680.0, |d| {
                                                d.max_w(px(136.0)).truncate()
                                            })
                                            .text_size(palette.fonts.sm)
                                            .text_color(palette.text_muted)
                                            .child(project_name.clone()),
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
                                div()
                                    .flex_1()
                                    .min_w(px(72.0))
                                    .text_size(palette.fonts.sm)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(thread_title.clone()),
                            )
                            .child(
                                h_flex()
                                    .id("hdr-branch-badge")
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .px_1p5()
                                    .py(px(2.0))
                                    .gap_1()
                                    .items_center()
                                    .rounded_sm()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_git.update(cx, |s, cx| {
                                            s.store.git_modal_open = true;
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::GitBranch)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .when(approx_bar_w < 680.0, |d| {
                                                d.max_w(px(116.0)).truncate()
                                            })
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(branch_label),
                                    ),
                            )
                        })
                        .when_some(sub_title, |this, sub| {
                            this.child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child(primary_mode.label_for(locale)),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(sub),
                            )
                        }),
                )
                // Right: Conditional urgent Approvals indicator + 3 quiet workspace toggles (Files / Diff / Terminal)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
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
                        .when(primary_mode == PrimaryMode::Workspace, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-toggle-files")
                                    .cursor_pointer()
                                    .size(px(28.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .bg(if files_open {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(files_tip).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_files.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::Files);
                                            if s.store.right_dock_open
                                                && s.store.right_dock_tab == RightDockTab::Files
                                            {
                                                s.refresh_live_git_diff(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::FolderOpen)
                                            .size(palette.icon(14.5))
                                            .text_color(if files_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id("hdr-diff-toggle")
                                    .cursor_pointer()
                                    .h(px(28.0))
                                    .min_w(px(28.0))
                                    .px_1p5()
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .bg(if diff_open {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(diff_tip.clone()).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_diff.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::Diff);
                                            if s.store.right_dock_open
                                                && s.store.right_dock_tab == RightDockTab::Diff
                                            {
                                                s.refresh_live_git_diff(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Diff)
                                            .size(palette.icon(14.5))
                                            .text_color(if diff_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .when(diff_add > 0 || diff_del > 0, |this| {
                                        this.child(
                                            h_flex()
                                                .gap_1()
                                                .text_size(palette.fonts.micro)
                                                .child(
                                                    div()
                                                        .text_color(palette.diff_add_fg)
                                                        .child(format!("+{diff_add}")),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(palette.diff_del_fg)
                                                        .child(format!("-{diff_del}")),
                                                ),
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
                                        Tooltip::new(term_tip.clone()).build(window, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_term.update(cx, |s, cx| {
                                            s.store.terminal_open = !s.store.terminal_open;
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
                                            if s.store.right_dock_open {
                                                if s.store.right_dock_tab == RightDockTab::DevPanel
                                                    && !s.store.is_dev_mode()
                                                {
                                                    s.store.right_dock_tab = RightDockTab::Files;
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
