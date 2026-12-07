use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, img, px,
};

use crate::domain::{Project, Thread, ToastLevel, UiDensity};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::service::AgentBackend;
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::T3Palette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, select_menu_row, toolbar_select_trigger,
};
use crate::ui::motion::{self, SessionDotKind};
use crate::ui::rail::brand_logo_path;
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

mod thread_row;
use thread_row::*;

/// Clean folder icon for project headers and breadcrumbs.
pub fn project_folder_icon(open: bool, palette: &T3Palette) -> Icon {
    Icon::new(if open {
        LucideIcon::FolderOpen
    } else {
        LucideIcon::Folder
    })
    .size(palette.icon(13.5))
    .text_color(palette.text_secondary)
}

/// Unified 252px Orca-inspired single Sidebar:
/// - Top `44px` brand header (`QioQio` + `← →` + collapse)
/// - Compact Quick-Nav (`New Thread`, `Providers & Models`, `Agents & Skills`)
/// - Lightweight Project Filter Dropdown (`All Projects` / project / `Add` / `Manage`) + Search
/// - Pinned + Recent groups sorted cleanly without status-based group jumping
pub fn render_sidebar(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    timeline_scroll_y: f32,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_mode = store.primary_mode;
    let radii = window_corner_radii(window, cx);
    let query = store.sidebar_search.trim().to_ascii_lowercase();
    let search_open = store.sidebar_search_open || !query.is_empty();
    let active_project_filter = store.sidebar_project_filter.clone();
    let pinned_open = store.pinned_group_open;
    let recent_open = store.recent_group_open;
    let active_thread_id = store.active_thread_id.clone();
    let can_back = store.can_navigate_back() || !store.page_nav_stack.is_empty();
    let can_fwd = store.can_navigate_forward();
    let discovered_sessions = store.discovered_sessions.clone();
    let attached_sid = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());

    let projects = store.projects.clone();
    let density = store.config.density;
    let matching_threads: Vec<Thread> = store
        .threads
        .iter()
        .filter(|th| {
            if let Some(ref pid) = active_project_filter
                && th.project_id != *pid
            {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            let agent_name = store
                .thread_agent_backend(&th.id)
                .display_name()
                .to_ascii_lowercase();
            let project_match = find_project(&projects, &th.project_id)
                .map(|p| p.name.to_ascii_lowercase().contains(&query))
                .unwrap_or(false);
            th.title.to_ascii_lowercase().contains(&query)
                || agent_name.contains(&query)
                || project_match
                || th
                    .workspace_strategy
                    .short_badge()
                    .to_ascii_lowercase()
                    .contains(&query)
        })
        .cloned()
        .collect();

    let mut pinned_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| th.pinned)
        .cloned()
        .collect();
    pinned_threads.sort_by(|a, b| {
        b.pinned_at_ms
            .cmp(&a.pinned_at_ms)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    let mut recent_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| !th.pinned)
        .cloned()
        .collect();
    recent_threads.sort_by_key(|a| std::cmp::Reverse(a.last_activity_ms));

    let show_project_subtitle = active_project_filter.is_none();
    let active_project_label = active_project_filter
        .as_deref()
        .and_then(|pid| find_project(&projects, pid))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| t(locale, UiText::SidebarAllProjects).to_owned());

    let st_ws = app_state.clone();
    let st_collapse = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new = app_state.clone();
    let st_res = app_state.clone();
    let st_int = app_state.clone();
    let st_set = app_state.clone();
    let st_search_toggle = app_state.clone();
    let st_pinned_toggle = app_state.clone();
    let st_recent_toggle = app_state.clone();
    let st_proj_menu = app_state.clone();
    let thread_counts_by_proj: std::collections::HashMap<String, usize> = {
        let mut counts = std::collections::HashMap::new();
        for th in &store.threads {
            *counts.entry(th.project_id.clone()).or_insert(0) += 1;
        }
        counts
    };
    let total_thread_count = store.threads.len();

    let unified_top = use_unified_top_titlebar();
    let collapse_tooltip = if cfg!(target_os = "macos") {
        tr(locale, "Hide Sidebar (⌘B)", "隐藏侧边栏 (⌘B)")
    } else {
        tr(locale, "Hide Sidebar (Ctrl+B)", "隐藏侧边栏 (Ctrl+B)")
    };
    let new_shortcut = if cfg!(target_os = "macos") {
        "⌘N"
    } else {
        "Ctrl+N"
    };
    let logo_path = brand_logo_path();

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(palette.bg_sidebar)
        .when(!unified_top, |this| this.rounded_tl(radii.top_left))
        .border_r_1()
        .border_color(palette.border_subtle)
        // Top 48px Header (Brand + Navigation + Collapse)
        .when(!unified_top, |this| {
            this.child(
                WindowDragHeader::new("sidebar-top-drag")
                    .h(px(48.0))
                    .w_full()
                    .flex()
                    .flex_row()
                    .px_3p5()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .id("rail-mode-Workspace")
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .py_0p5()
                            .rounded_md()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                st_ws.update(cx, |s, cx| {
                                    s.store.primary_mode = PrimaryMode::Workspace;
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .w(px(23.0))
                                    .h(px(23.0))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(img(logo_path).size(px(23.0))),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(15.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child("QioQio"),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                icon_button(
                                    "sb-nav-back",
                                    LucideIcon::ArrowLeft,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(locale, "Previous thread", "上一条对话"))
                                .text_color(if can_back {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted.opacity(0.4)
                                })
                                .on_click(move |_, _, cx| {
                                    st_back.update(cx, |s, cx| {
                                        s.store.navigate_back();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                icon_button(
                                    "sb-nav-fwd",
                                    LucideIcon::ArrowRight,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .tooltip(tr(locale, "Next thread", "下一条对话"))
                                .text_color(if can_fwd {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted.opacity(0.4)
                                })
                                .on_click(move |_, _, cx| {
                                    st_fwd.update(cx, |s, cx| {
                                        s.store.navigate_forward();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                icon_button(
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
                                }),
                            ),
                    ),
            )
        })
        // Clean Primary Nav (New Thread / Providers & Models / Agents & Skills)
        .child(
            v_flex()
                .px_3()
                .pt_2()
                .pb_4()
                .gap_0p5()
                .child(
                    h_flex()
                        .id("sb-new-thread")
                        .cursor_pointer()
                        .w_full()
                        .h(px(34.0))
                        .px_2p5()
                        .rounded_md()
                        .items_center()
                        .justify_between()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_new.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Workspace;
                                let scope_proj = s.store.sidebar_project_filter.clone();
                                s.store.create_thread(scope_proj, None);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    Icon::new(LucideIcon::SquarePen)
                                        .size(palette.icon(16.5))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(t(locale, UiText::SidebarNewThread)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(new_shortcut),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("rail-mode-Resources")
                        .cursor_pointer()
                        .w_full()
                        .h(px(34.0))
                        .px_2p5()
                        .rounded_md()
                        .items_center()
                        .gap_2p5()
                        .bg(if active_mode == PrimaryMode::Resources {
                            palette.bg_row_hover
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_res.update(cx, |s, cx| {
                                s.store.navigate_to_mode(
                                    PrimaryMode::Resources,
                                    timeline_scroll_y,
                                    false,
                                );
                                s.scan_local_credentials(cx);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_providers(cx);
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Layers)
                                .size(palette.icon(16.5))
                                .text_color(if active_mode == PrimaryMode::Resources {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(if active_mode == PrimaryMode::Resources {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if active_mode == PrimaryMode::Resources {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                })
                                .truncate()
                                .child(t(locale, UiText::SidebarNavProviders)),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("rail-mode-Integrations")
                        .cursor_pointer()
                        .w_full()
                        .h(px(34.0))
                        .px_2p5()
                        .rounded_md()
                        .items_center()
                        .gap_2p5()
                        .bg(if active_mode == PrimaryMode::Integrations {
                            palette.bg_row_hover
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_int.update(cx, |s, cx| {
                                s.store.navigate_to_mode(
                                    PrimaryMode::Integrations,
                                    timeline_scroll_y,
                                    false,
                                );
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_integrations(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Blocks)
                                .size(palette.icon(16.5))
                                .text_color(if active_mode == PrimaryMode::Integrations {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(if active_mode == PrimaryMode::Integrations {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if active_mode == PrimaryMode::Integrations {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                })
                                .truncate()
                                .child(t(locale, UiText::SidebarNavAgents)),
                        )
                        .test_support(),
                ),
        )
        // Lightweight Project Filter Bar + Search toggle (replaces stacked Threads | Projects tabs)
        .child({
            let proj_menu_items = projects.clone();
            let active_pid_menu = active_project_filter.clone();
            let pal_pop = *palette;
            let proj_popover = Popover::new("sb-project-filter-popover")
                .anchor(Anchor::BottomLeft)
                .offset(px(4.0))
                .p_0()
                .overflow_hidden()
                .trigger(toolbar_select_trigger(
                    "sb-project-filter",
                    Some(
                        Icon::new(if active_project_filter.is_some() {
                            LucideIcon::Folder
                        } else {
                            LucideIcon::Layers
                        })
                        .size(palette.controls.icon_sm)
                        .text_color(palette.text_secondary)
                        .into_any_element(),
                    ),
                    active_project_label,
                    None,
                    None,
                    palette.text_primary,
                    Some(px(194.0)),
                    palette,
                ))
                .content(move |_, _, cx| {
                    let pop = cx.entity();
                    let st_all = st_proj_menu.clone();
                    let st_add = st_proj_menu.clone();
                    let st_manage = st_proj_menu.clone();
                    let all_selected = active_pid_menu.is_none();

                    v_flex()
                        .id("sb-project-menu")
                        .w(px(244.0))
                        .bg(pal_pop.bg_surface_elevated)
                        .p_1p5()
                        .gap_0p5()
                        .child(select_menu_row(
                            "sb-proj-opt-all",
                            Some(
                                Icon::new(LucideIcon::Layers)
                                    .size(pal_pop.controls.icon_sm)
                                    .text_color(pal_pop.text_secondary)
                                    .into_any_element(),
                            ),
                            t(locale, UiText::SidebarAllProjects),
                            Some(total_thread_count.to_string().into()),
                            all_selected,
                            None,
                            &pal_pop,
                            move |window, cx| {
                                st_all.update(cx, |s, cx| {
                                    s.store.sidebar_project_filter = None;
                                    cx.notify();
                                });
                                pop.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .children(proj_menu_items.iter().map(|proj| {
                            let pop_p = cx.entity();
                            let st_p = st_proj_menu.clone();
                            let pid = proj.id.clone();
                            let pid_click = proj.id.clone();
                            let is_sel = active_pid_menu.as_deref() == Some(pid.as_str());
                            let count = thread_counts_by_proj.get(&pid).copied().unwrap_or(0);
                            select_menu_row(
                                ElementId::Name(format!("sb-proj-opt-{pid}").into()),
                                Some(project_folder_icon(false, &pal_pop).into_any_element()),
                                proj.name.clone(),
                                Some(count.to_string().into()),
                                is_sel,
                                None,
                                &pal_pop,
                                move |window, cx| {
                                    let p_filter = pid_click.clone();
                                    st_p.update(cx, |s, cx| {
                                        s.store.sidebar_project_filter = Some(p_filter);
                                        cx.notify();
                                    });
                                    pop_p.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            )
                        }))
                        .child(div().my_1().h(px(1.0)).bg(pal_pop.border_subtle))
                        .child({
                            let pop_add = cx.entity();
                            h_flex()
                                .id("sb-proj-opt-add")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .hover(|s| s.bg(pal_pop.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    pop_add.update(cx, |p, cx| p.dismiss(window, cx));
                                    st_add.update(cx, |s, cx| {
                                        s.store.command_palette_open = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::FolderPlus)
                                        .size(pal_pop.icon(13.5))
                                        .text_color(pal_pop.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(pal_pop.fonts.xs)
                                        .text_color(pal_pop.text_primary)
                                        .child(t(locale, UiText::SidebarAddProject)),
                                )
                                .test_support()
                        })
                        .child({
                            let pop_m = cx.entity();
                            h_flex()
                                .id("sb-proj-opt-manage")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .hover(|s| s.bg(pal_pop.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    pop_m.update(cx, |p, cx| p.dismiss(window, cx));
                                    st_manage.update(cx, |s, cx| {
                                        s.store.settings_tab = SettingsTab::GitWorktrees;
                                        s.store.navigate_to_mode(
                                            PrimaryMode::Settings,
                                            timeline_scroll_y,
                                            false,
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Settings2)
                                        .size(pal_pop.icon(13.5))
                                        .text_color(pal_pop.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(pal_pop.fonts.xs)
                                        .text_color(pal_pop.text_primary)
                                        .child(t(locale, UiText::SidebarManageProjects)),
                                )
                                .test_support()
                        })
                        .test_support()
                });

            h_flex()
                .mx_2p5()
                .px_0p5()
                .pb_1p5()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(proj_popover)
                .child(
                    icon_button(
                        "sb-search-toggle",
                        LucideIcon::Search,
                        ControlSize::Compact,
                        palette,
                    )
                    .tooltip(tr(locale, "Filter threads", "筛选对话"))
                    .when(search_open, |b| b.bg(palette.bg_row_active))
                    .on_click(move |_, _, cx| {
                        st_search_toggle.update(cx, |s, cx| {
                            s.store.sidebar_search_open = !s.store.sidebar_search_open;
                            cx.notify();
                        });
                    }),
                )
        })
        // Animated expandable Search Input (only takes vertical space when toggled open)
        .when(search_open, |this| {
            this.child(motion::animate_expand_reveal(
                h_flex()
                    .mx_2p5()
                    .mb_1p5()
                    .px_2()
                    .h(palette.controls.compact_h)
                    .items_center()
                    .gap_1p5()
                    .rounded(palette.controls.radius_sm)
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        Icon::new(LucideIcon::Search)
                            .size(palette.controls.icon_sm)
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(search_input).small().appearance(false)),
                    ),
                "anim-sb-search-box",
            ))
        })
        // Main Scrollable Thread / Project List (32px borderless single-line Orca rows)
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .py_1()
                .gap_1p5()
                .overflow_y_scrollbar()
                .id("sidebar-scroll-list")
                .when(!discovered_sessions.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .px_1p5()
                            .pb_1p5()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(tr(locale, "Live sessions", "活跃后台会话")),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(discovered_sessions.len().to_string()),
                                    ),
                            )
                            .children(discovered_sessions.into_iter().take(4).map(|sess| {
                                let is_attached =
                                    attached_sid.as_deref() == Some(sess.session_id.as_str());
                                let sid = sess.session_id.clone();
                                let target = sess.ipc_target.clone();
                                let st_att = app_state.clone();
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.fonts.micro)
                                            .text_color(if is_attached {
                                                palette.accent
                                            } else {
                                                palette.text_secondary
                                            })
                                            .child(sess.session_id.clone()),
                                    )
                                    .when_some(target, |row, ipc_target| {
                                        row.child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("sb-live-attach-{}", sess.session_id)
                                                        .into(),
                                                ),
                                                if is_attached {
                                                    tr(locale, "Live", "已连接")
                                                } else {
                                                    tr(locale, "Attach", "接入")
                                                },
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let session_id = sid.clone();
                                                let target_str = ipc_target.clone();
                                                st_att.update(cx, |s, cx| {
                                                    s.attach_discovered_session(
                                                        session_id,
                                                        target_str,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                    })
                            })),
                    )
                })
                .when(matching_threads.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .py_8()
                            .text_center()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(t(locale, UiText::SidebarNoThreads)),
                    )
                })
                .when(!matching_threads.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .id("sb-group-pinned")
                            .pt_1()
                            .gap_1()
                            .child(render_collapsible_group_header(
                                "sb-pinned-toggle",
                                t(locale, UiText::SidebarGroupPinned),
                                pinned_threads.len(),
                                pinned_open,
                                palette,
                                move |cx| {
                                    st_pinned_toggle.update(cx, |s, cx| {
                                        s.store.pinned_group_open = !s.store.pinned_group_open;
                                        cx.notify();
                                    });
                                },
                            ))
                            .when(pinned_open, |grp| {
                                grp.when(pinned_threads.is_empty(), |g| {
                                    g.child(
                                        div()
                                            .px_2p5()
                                            .py_1()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::SidebarPinHint)),
                                    )
                                })
                                .when(!pinned_threads.is_empty(), |g| {
                                    g.child(
                                        v_flex()
                                            .gap_2()
                                            .children(pinned_threads.iter().map(|thread| {
                                                render_orca_thread_row(
                                                    app_state,
                                                    thread,
                                                    store.thread_agent_backend(&thread.id),
                                                    find_project(&projects, &thread.project_id),
                                                    active_thread_id.as_deref()
                                                        == Some(thread.id.as_str()),
                                                    show_project_subtitle,
                                                    "pinned",
                                                    density,
                                                    locale,
                                                    palette,
                                                )
                                            })),
                                    )
                                })
                            }),
                    )
                    .child(
                        v_flex()
                            .id("sb-group-recent")
                            .pt_3()
                            .gap_1()
                            .child(render_collapsible_group_header(
                                "sb-recent-toggle",
                                t(locale, UiText::SidebarGroupRecent),
                                recent_threads.len(),
                                recent_open,
                                palette,
                                move |cx| {
                                    st_recent_toggle.update(cx, |s, cx| {
                                        s.store.recent_group_open = !s.store.recent_group_open;
                                        cx.notify();
                                    });
                                },
                            ))
                            .when(recent_open, |grp| {
                                grp.when(recent_threads.is_empty(), |g| {
                                    g.child(
                                        div()
                                            .px_2p5()
                                            .py_1()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::SidebarNoThreads)),
                                    )
                                })
                                .when(!recent_threads.is_empty(), |g| {
                                    g.child(
                                        v_flex()
                                            .gap_2()
                                            .children(recent_threads.iter().map(|thread| {
                                                render_orca_thread_row(
                                                    app_state,
                                                    thread,
                                                    store.thread_agent_backend(&thread.id),
                                                    find_project(&projects, &thread.project_id),
                                                    active_thread_id.as_deref()
                                                        == Some(thread.id.as_str()),
                                                    show_project_subtitle,
                                                    "recent",
                                                    density,
                                                    locale,
                                                    palette,
                                                )
                                            })),
                                    )
                                })
                            }),
                    )
                }),
        )
        // Sidebar Footer: Settings + Version
        .child(
            h_flex()
                .mx_3()
                .py_2()
                .border_t_1()
                .border_color(palette.border_subtle)
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .id("rail-mode-Settings")
                        .cursor_pointer()
                        .h(px(28.0))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .bg(if active_mode == PrimaryMode::Settings {
                            palette.bg_row_hover
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_set.update(cx, |s, cx| {
                                s.store.navigate_to_mode(
                                    PrimaryMode::Settings,
                                    timeline_scroll_y,
                                    false,
                                );
                                s.store.settings_open = false;
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Settings)
                                .size(palette.icon(15.0))
                                .text_color(if active_mode == PrimaryMode::Settings {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(if active_mode == PrimaryMode::Settings {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if active_mode == PrimaryMode::Settings {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                })
                                .child(t(locale, UiText::ModeSettings)),
                        )
                        .test_support(),
                )
                .child(
                    div()
                        .px_1p5()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child("v0.8"),
                ),
        )
}

fn find_project<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.id == id)
}

fn render_collapsible_group_header(
    id: &'static str,
    label: &str,
    count: usize,
    expanded: bool,
    palette: &T3Palette,
    on_toggle: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded_md()
        .items_center()
        .justify_between()
        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.6)))
        .on_click(move |_, _, cx| on_toggle(cx))
        .child(
            div()
                .text_size(palette.fonts.micro)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(count.to_string()),
                )
                .child(
                    Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(palette.icon(11.5))
                    .text_color(palette.text_muted),
                ),
        )
        .test_support()
}

