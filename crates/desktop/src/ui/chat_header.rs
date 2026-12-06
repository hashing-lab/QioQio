use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};

use crate::domain::RightDockTab;
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::T3Palette;
use crate::ui::rail::brand_logo_path;
use crate::ui::sidebar::project_folder_icon;
use crate::ui::window_drag::use_unified_top_titlebar;

/// Ultra-clean Mac T3 Code 48px unified top bar (Images 3–7):
/// Left: `[Folder] Project / Thread` (plus brand mark & Sidebar/Nav controls in macOS unified mode)
/// Right: 4 uncluttered icon controls (Git/Diff, Bottom Terminal, Right Surface, Dev Panel)
pub fn render_chat_header(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let primary_mode = store.primary_mode;
    let rail_open = store.rail_open;
    let sidebar_open = store.sidebar_open;
    let can_back = store.can_navigate_back();
    let can_fwd = store.can_navigate_forward();
    let unified_top = use_unified_top_titlebar();
    let viewport_w = f32::from(window.viewport_size().width);
    let left_chrome_w = if unified_top {
        0.0
    } else {
        (if rail_open { 48.0 } else { 0.0 })
            + (if primary_mode == PrimaryMode::Workspace && sidebar_open {
                258.0
            } else {
                0.0
            })
    };
    // Reserve space for platform window controls:
    // - macOS: gpui-kit TitleBar adds 80px left inset for native traffic lights.
    // - Linux/Windows: right-side `- [] x` controls + 12px left inset.
    let window_controls_reserve = if cfg!(target_os = "macos") {
        if window.is_fullscreen() { 24.0 } else { 88.0 }
    } else {
        164.0
    };
    let bar_max_w = (viewport_w - left_chrome_w - window_controls_reserve).max(260.0);
    let mod_key = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    let sb_toggle_tip = if sidebar_open {
        format!("Hide Sidebar ({mod_key}B)")
    } else {
        format!("Show Sidebar ({mod_key}B)")
    };
    let term_tip = format!("Toggle Terminal Drawer ({mod_key}J)");
    let dev_tip = if cfg!(target_os = "macos") {
        "Developer Panel (⌘⇧D)".to_string()
    } else {
        "Developer Panel (Ctrl+Shift+D)".to_string()
    };
    let right_dock_open = store.right_dock_open;
    let diff_open = right_dock_open && store.right_dock_tab == RightDockTab::Diff;
    let dev_open = right_dock_open && store.right_dock_tab == RightDockTab::DevPanel;
    let show_dev_tools = store.config.show_developer_tools || dev_open;
    let terminal_open = store.terminal_open;
    let pending_approvals = store.pending_approvals_count();
    let approvals_open = store.approvals_drawer_open;
    let gw_live = store.http_client.gateway_config().is_some();
    let env_blocking = store
        .env_check_report
        .as_ref()
        .map_or(0, crate::infra::env_check::EnvCheckReport::blocking_count);
    let proxy_enabled = store
        .live_runtime_status
        .as_ref()
        .is_some_and(|st| matches!(st.system_proxy.state, qioqio_contract::api::HealthState::Ok));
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
    let (thread_title, diff_add, diff_del) = store
        .active_thread()
        .map(|t| (t.title.clone(), t.diff_added, t.diff_removed))
        .unwrap_or_else(|| ("New thread".to_string(), 0, 0));

    let st_sb = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new_in_proj = app_state.clone();
    let st_appr = app_state.clone();
    let st_health = app_state.clone();
    let st_diff = app_state.clone();
    let st_term = app_state.clone();
    let st_right = app_state.clone();
    let st_dev = app_state.clone();
    let logo_path = brand_logo_path();

    TitleBar::new()
        .h(px(48.0))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .bg(palette.bg_titlebar)
        .when(
            !unified_top
                && (rail_open || (primary_mode == PrimaryMode::Workspace && sidebar_open)),
            |this| this.rounded_tl(px(0.0)),
        )
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w(px(bar_max_w))
                .max_w(px(bar_max_w))
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .px_3()
                .pr_2()
                .items_center()
                .justify_between()
                .gap_2()
                // Left: Brand/Sidebar controls (unified macOS bar) + `[Folder] Project / Thread`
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
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(img(logo_path.clone()).size(px(24.0))),
                            )
                            .when(primary_mode == PrimaryMode::Workspace, |row| {
                                row.child(
                                    h_flex()
                                        .id("hdr-toggle-sb")
                                        .cursor_pointer()
                                        .size(px(28.0))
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
                                            Icon::new(if sidebar_open {
                                                LucideIcon::PanelLeftClose
                                            } else {
                                                LucideIcon::PanelLeftOpen
                                            })
                                            .size(palette.icon(15.5))
                                            .text_color(palette.text_secondary),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .id("hdr-nav-back")
                                        .cursor_pointer()
                                        .size(px(26.0))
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
                                                .size(palette.icon(15.0))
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
                                        .size(px(26.0))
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
                                                .size(palette.icon(15.0))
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
                            !unified_top && primary_mode == PrimaryMode::Workspace && !sidebar_open,
                            |this| {
                                let st_sb_open = app_state.clone();
                                this.child(
                                    Button::new("hdr-open-sb")
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(LucideIcon::PanelLeftOpen))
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
                                            .text_size(palette.fs(13.0))
                                            .text_color(palette.text_muted)
                                            .child(project_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.fs(13.0))
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(palette.fs(13.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(thread_title.clone()),
                            )
                        })
                        .when_some(sub_title, |this, sub| {
                            this.child(
                                div()
                                    .text_size(palette.fs(13.0))
                                    .text_color(palette.text_muted)
                                    .child(primary_mode.label_for(locale)),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(13.0))
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(13.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(sub),
                            )
                        }),
                )
                // Right: Quiet flat status readout + compact approvals icon + workspace panel toggles (NO pills)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        // Compact flat health dots + plain text (never a pill/card)
                        .child(
                            h_flex()
                                .id("hdr-health-status")
                                .cursor_pointer()
                                .h(px(28.0))
                                .px_2()
                                .gap_2p5()
                                .items_center()
                                .rounded_md()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default();
                                })
                                .on_click(move |_, _, cx| {
                                    st_health.update(cx, |s, cx| {
                                        s.store.primary_mode = PrimaryMode::Settings;
                                        s.store.settings_tab = SettingsTab::Environment;
                                        s.refresh_env_self_check(cx);
                                        cx.notify();
                                    });
                                })
                                .when(env_blocking > 0, |row| {
                                    row.child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .w(px(6.0))
                                                    .h(px(6.0))
                                                    .rounded_full()
                                                    .bg(palette.danger),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(12.0))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.danger)
                                                    .child(format!("{env_blocking} check")),
                                            ),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(if gw_live {
                                                    palette.success
                                                } else {
                                                    palette.text_muted
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child("GW"),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(if proxy_enabled {
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(palette.success)
                                        } else {
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .border_1()
                                                .border_color(palette.text_muted)
                                        })
                                        .child(
                                            div()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child("Proxy"),
                                        ),
                                ),
                        )
                        // Compact Pending Approvals icon + numeric count (plain button, NOT a pill)
                        .child(
                            h_flex()
                                .id("hdr-approvals-btn")
                                .cursor_pointer()
                                .h(px(28.0))
                                .px_2()
                                .gap_1()
                                .items_center()
                                .rounded_md()
                                .bg(if approvals_open {
                                    palette.bg_row_active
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
                                .child(
                                    Icon::new(LucideIcon::Bell)
                                        .size(palette.icon(15.5))
                                        .text_color(if pending_approvals > 0 {
                                            palette.warning
                                        } else {
                                            palette.text_muted
                                        }),
                                )
                                .when(pending_approvals > 0, |this| {
                                    this.child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.warning)
                                            .child(pending_approvals.to_string()),
                                    )
                                }),
                        )
                        .when(primary_mode == PrimaryMode::Workspace, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-diff-toggle")
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .min_w(px(32.0))
                                    .px_2()
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .gap_1p5()
                                    .bg(if diff_open {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(palette.bg_row_hover))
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
                                            .size(palette.icon(15.5))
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
                                                .text_size(palette.fs(11.0))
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
                                    }),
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
                                            .size(palette.icon(15.5))
                                            .text_color(if terminal_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("hdr-surface")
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
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_right.update(cx, |s, cx| {
                                            if s.store.right_dock_open {
                                                s.store.right_dock_open = false;
                                            } else {
                                                s.store.right_dock_open = true;
                                                s.store.right_dock_tab =
                                                    RightDockTab::SurfacePicker;
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::PanelRight)
                                            .size(palette.icon(15.5))
                                            .text_color(if right_dock_open {
                                                palette.text_primary
                                            } else {
                                                palette.text_muted
                                            }),
                                    ),
                            )
                            .when(show_dev_tools, |row| {
                                row.child(
                                    h_flex()
                                        .id("hdr-dev")
                                        .cursor_pointer()
                                        .size(px(28.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .bg(if dev_open {
                                            palette.warning_soft
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(dev_tip.clone()).build(window, cx)
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_dev.update(cx, |s, cx| {
                                                s.store.toggle_right_dock(RightDockTab::DevPanel);
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::Bug)
                                                .size(palette.icon(15.5))
                                                .text_color(if dev_open {
                                                    palette.warning
                                                } else {
                                                    palette.text_muted
                                                }),
                                        ),
                                )
                            })
                        }),
                ),
        )
}
