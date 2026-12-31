use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};

use crate::domain::{Project, Thread, UiDensity};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::service::AgentBackend;
use crate::state::{AppState, PrimaryMode};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, FLOATING_BUBBLE_PADDING, action_button, bubble_divider,
    bubble_menu_row, icon_button, inline_label, optical_text_align, row_icon_button,
    select_menu_row, style_floating_bubble, toolbar_filter_trigger,
};
use crate::ui::motion;
use crate::ui::brand_icons::render_brand_wordmark;
use crate::ui::popover::FloatingPopover;
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

mod project_groups;
mod settings_sidebar;
mod thread_context_menu;
mod thread_row;
mod title_elide;
mod visible_rows;
use visible_rows::SidebarRows;
pub(crate) use thread_row::format_sidebar_age;
use project_groups::{render_project_grouped_threads, render_project_section_bar};
use settings_sidebar::render_settings_sidebar;
use thread_row::*;
use title_elide::disambiguate_sibling_titles;

/// Clean folder icon for project headers, dropdowns, and breadcrumbs.
/// Remote SSH projects render a two-tone folder with a bottom-right network globe badge.
pub fn project_folder_icon(open: bool, remote: bool, palette: &DesktopPalette) -> AnyElement {
    let size_px = palette.icon(14.0);
    if remote {
        return crate::ui::brand_icons::render_remote_folder_icon(open, size_px, palette);
    }
    Icon::new(if open {
        LucideIcon::FolderOpen
    } else {
        LucideIcon::Folder
    })
    .size(size_px)
    .text_color(palette.text_muted)
    .into_any_element()
}

/// Unified 264px single Sidebar:
/// - Top `48px` brand header (`QioQio` + Search + `← →` + collapse)
/// - Focused primary action (`New Thread`) — Models & Extensions live cleanly inside Settings
/// - Project Filter Dropdown (`All Projects` / project / `Add` / `Manage`) + Pinned + Recent + Archived
/// - Full-width Settings footer (`⌘,` / `Ctrl+,`)
pub fn render_sidebar(
    app_state: &Entity<AppState>,
    settings_search_input: &Entity<InputState>,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    if matches!(
        app_state.read(cx).store.primary_mode,
        PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations
    ) {
        return render_settings_sidebar(app_state, settings_search_input, palette, window, cx);
    }
    let store = &app_state.read(cx).store;
    let rows = SidebarRows::new(&store.sidebar_selection);
    let locale = store.active_locale();
    let active_mode = store.primary_mode;
    let radii = window_corner_radii(window, cx);
    let query = store.sidebar_search.trim().to_ascii_lowercase();
    let active_project_filter = store.sidebar_project_filter.clone();
    let organize_mode = store.config.sidebar_organize_mode;
    let sort_order = store.config.sidebar_sort_order;
    let expanded_project_lists = store.expanded_project_lists.clone();
    let pinned_open = store.pinned_group_open;
    let recent_open = store.recent_group_open;
    let archived_open = store.archived_group_open;
    let active_thread_id =
        if matches!(
            active_mode,
            PrimaryMode::Schedules | PrimaryMode::RemoteAccess | PrimaryMode::Assets
        ) {
            None
        } else {
            store.active_thread_id.clone()
        };
    let remote_hub_live = store.desktop_remote_hub.is_some();
    let remote_hub_pending = store.desktop_remote_hub.as_ref().map_or(0, |hub| {
        hub.pending_pairings()
            .into_iter()
            .filter(|c| c.status == qioqio_daemon::PairChallengeStatus::PendingApproval)
            .count()
    });
    let quick_search_open = store.command_palette_open;
    let can_back = store.can_navigate_back() || !store.page_nav_stack.is_empty();
    let can_fwd = store.can_navigate_forward();
    let discovered_sessions = store.discovered_sessions.clone();
    let attached_sid = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());

    let projects: Vec<Project> = store.user_projects().cloned().collect();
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
                .unwrap_or_else(|| {
                    th.project_id == crate::domain::NO_PROJECT_ID
                        && ("general".contains(&query)
                            || "no project".contains(&query)
                            || "普通会话".contains(&query)
                            || "无项目".contains(&query))
                });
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
        .filter(|th| !th.archived && th.pinned)
        .cloned()
        .collect();
    pinned_threads.sort_by(|a, b| {
        b.pinned_at_ms
            .cmp(&a.pinned_at_ms)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    let mut standalone_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| !th.archived && !th.pinned && find_project(&projects, &th.project_id).is_none())
        .cloned()
        .collect();
    standalone_threads.sort_by_key(|th| {
        let ts = match sort_order {
            crate::domain::SidebarSortOrder::RecentlyUpdated => th.last_activity_ms,
            crate::domain::SidebarSortOrder::Created => {
                if th.created_at_ms > 0 {
                    th.created_at_ms
                } else {
                    th.last_activity_ms
                }
            }
        };
        std::cmp::Reverse(ts)
    });

    let project_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| !th.archived && !th.pinned && find_project(&projects, &th.project_id).is_some())
        .cloned()
        .collect();

    let mut archived_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| th.archived)
        .cloned()
        .collect();
    archived_threads.sort_by(|a, b| {
        b.archived_at_ms
            .cmp(&a.archived_at_ms)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    let st_ws = app_state.clone();
    let st_collapse = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new = app_state.clone();
    let st_assets = app_state.clone();
    let st_schedules = app_state.clone();
    let st_set = app_state.clone();
    let st_search_top = app_state.clone();
    let st_search_unified = app_state.clone();
    let st_pinned_toggle = app_state.clone();
    let st_recent_toggle = app_state.clone();
    let st_standalone_new = app_state.clone();
    let st_archived_toggle = app_state.clone();
    let thread_counts_by_proj: std::collections::HashMap<String, usize> = {
        let mut counts = std::collections::HashMap::new();
        for th in store
            .threads
            .iter()
            .filter(|t| !t.archived && find_project(&projects, &t.project_id).is_some())
        {
            *counts.entry(th.project_id.clone()).or_insert(0) += 1;
        }
        counts
    };
    let total_project_thread_count: usize = thread_counts_by_proj.values().sum();
    let show_recent_section =
        active_project_filter.is_none() && (!standalone_threads.is_empty() || query.is_empty());

    let unified_top = use_unified_top_titlebar();
    let hints = crate::ui::shortcut_hints::ShortcutHints::for_window(window);
    let show_shortcuts = hints.primary();
    let search_tooltip = tr(locale, "Search QioQio", "搜索 QioQio");
    let collapse_tooltip = tr(locale, "Hide sidebar", "隐藏侧边栏");
    let new_shortcut = crate::ui::shortcut_hints::ShortcutHints::primary_label("N");
    let settings_shortcut = crate::ui::shortcut_hints::ShortcutHints::primary_label(",");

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
                            .role(gpui_kit::Role::Button)
                            .aria_label(tr(locale, "Workspace", "工作区"))
                            .cursor_pointer()
                            .items_center()
                            .px_1()
                            .py_1()
                            .rounded_md()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .tooltip(move |window, cx| {
                                Tooltip::new(tr(locale, "Return to workspace", "返回工作区"))
                                    .build(window, cx)
                            })
                            .on_click(move |_, _, cx| {
                                st_ws.update(cx, |s, cx| {
                                    s.store.primary_mode = PrimaryMode::Workspace;
                                    cx.notify();
                                });
                            })
                            .child(render_brand_wordmark(px(21.0), palette))
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                row_icon_button(
                                    "sb-search-toggle",
                                    LucideIcon::Search,
                                    ControlSize::Compact,
                                    palette,
                                    cx,
                                )
                                .accessibility_label(search_tooltip)
                                .tooltip(search_tooltip)
                                .when(quick_search_open, |b| b.bg(palette.bg_row_active))
                                .on_click(move |_, _, cx| {
                                    st_search_top.update(cx, |s, cx| {
                                        s.store.open_quick_search();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                icon_button(
                                    "sb-nav-back",
                                    LucideIcon::ArrowLeft,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!can_back)
                                .accessibility_label(tr(locale, "Previous thread", "上一条对话"))
                                .tooltip(tr(locale, "Previous thread", "上一条对话"))
                                .text_color(palette.text_secondary)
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
                                .disabled(!can_fwd)
                                .accessibility_label(tr(locale, "Next thread", "下一条对话"))
                                .tooltip(tr(locale, "Next thread", "下一条对话"))
                                .text_color(palette.text_secondary)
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
                                .accessibility_label(collapse_tooltip)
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
        // Clean Primary Action (New Thread + Search on macOS unified titlebar; Models & Extensions now live in Settings)
        .child(
            v_flex()
                .mx_2()
                .pt_1()
                .pb_2()
                .gap_0p5()
                .border_b_1()
                .border_color(palette.border_subtle.opacity(0.65))
                .when(unified_top, |nav| {
                    let search_shortcut = crate::ui::shortcut_hints::ShortcutHints::primary_label("K");
                    nav.child(
                        h_flex()
                            .id("sb-search-toggle")
                            .role(gpui_kit::Role::Button)
                            .aria_label(search_tooltip)
                            .cursor_pointer()
                            .w_full()
                            .h(palette.controls.default_h)
                            .px_2p5()
                            .rounded(palette.controls.radius_md)
                            .items_center()
                            .justify_between()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                st_search_unified.update(cx, |s, cx| {
                                    s.store.open_quick_search();
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        Icon::new(LucideIcon::Search)
                                            .size(palette.icon(15.0))
                                            .text_color(palette.text_secondary),
                                    )
                                    .child(
                                        inline_label(
                                            tr(locale, "Search", "搜索"),
                                            palette.fonts.sm,
                                            palette,
                                        )
                                        .text_color(palette.text_secondary),
                                    ),
                            )
                            .when(show_shortcuts, |row| {
                                row.child(
                                    sidebar_shortcut("sb-shortcut-search", search_shortcut, palette),
                                )
                            })
                            .test_support(),
                    )
                })
                .child(
                    crate::ui::controls::control_button(
                        "sb-new-thread",
                        crate::ui::controls::ControlTone::Ghost,
                        crate::ui::controls::ControlSize::Default,
                        palette,
                    )
                        .w_full()
                        .px_2p5()
                        .tab_stop(true)
                        .accessibility_label(t(locale, UiText::SidebarNewThread))
                        .on_click(move |_, _, cx| {
                            st_new.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Workspace;
                                let scope_proj = s.store.sidebar_project_filter.clone();
                                s.store.create_thread(scope_proj, None);
                                s.probe_acp_models_for_backend(
                                    s.store.active_agent_backend,
                                    false,
                                    cx,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2p5()
                                        .child(
                                            Icon::new(LucideIcon::SquarePen)
                                                .size(palette.icon(15.0))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            inline_label(
                                                t(locale, UiText::SidebarNewThread),
                                                palette.fonts.sm,
                                                palette,
                                            )
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary),
                                        ),
                                )
                                .when(show_shortcuts, |row| {
                                    row.child(
                                        sidebar_shortcut("sb-shortcut-new-thread", new_shortcut, palette),
                                    )
                                })
                        ),
                )
                .child({
                    let assets_active = active_mode == PrimaryMode::Assets;
                    crate::ui::controls::control_button(
                        "sb-assets",
                        crate::ui::controls::ControlTone::Ghost,
                        crate::ui::controls::ControlSize::Default,
                        palette,
                    )
                    .w_full()
                    .px_2p5()
                    .accessibility_label(tr(locale, "Assets", "资产"))
                    .selected(assets_active)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2p5()
                            .child(
                                Icon::new(LucideIcon::Layers)
                                    .size(palette.icon(15.0))
                                    .text_color(if assets_active {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                            )
                            .child(
                                inline_label(
                                    tr(locale, "Assets", "资产"),
                                    palette.fonts.sm,
                                    palette,
                                )
                                .font_weight(if assets_active {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if assets_active {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                }),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        st_assets.update(cx, |s, cx| {
                            s.store.open_assets_explorer(timeline_scroll_y);
                            cx.notify();
                        });
                    })
                })
                .child({
                    let sched_active = active_mode == PrimaryMode::Schedules;
                    crate::ui::controls::control_button(
                        "sb-schedules",
                        crate::ui::controls::ControlTone::Ghost,
                        crate::ui::controls::ControlSize::Default,
                        palette,
                    )
                    .w_full()
                    .px_2p5()
                    .accessibility_label(tr(locale, "Schedules", "定时任务"))
                    .selected(sched_active)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2p5()
                            .child(
                                Icon::new(LucideIcon::CalendarClock)
                                    .size(palette.icon(15.0))
                                    .text_color(if sched_active {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                            )
                            .child(
                                inline_label(
                                    tr(locale, "Schedules", "定时任务"),
                                    palette.fonts.sm,
                                    palette,
                                )
                                .font_weight(if sched_active {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if sched_active {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                }),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        st_schedules.update(cx, |s, cx| {
                            if s.store.primary_mode != PrimaryMode::Schedules {
                                s.store.open_schedules_page();
                                s.refresh_schedules_from_daemon(cx);
                                cx.notify();
                            }
                        });
                    })
                })
                .child({
                    let pal_pop = *palette;
                    let st_more_remote = app_state.clone();
                    let remote_modal_open = store.remote_access_modal_open;
                    let remote_trailing: Option<SharedString> = if remote_hub_pending > 0 {
                        Some(
                            match locale {
                                Locale::ZhCn => format!("新设备 {remote_hub_pending}"),
                                Locale::EnUs => format!("Pending {remote_hub_pending}"),
                            }
                            .into(),
                        )
                    } else {
                        None
                    };
                    FloatingPopover::new("sb-more-popover")
                        .full_width()
                        .placement(Placement::Right)
                        .align(Align::Center)
                        .offset(px(16.0))
                        .trigger(
                            crate::ui::controls::control_button(
                                "sb-more",
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .w_full()
                            .px_2p5()
                            .accessibility_label(tr(locale, "More", "更多"))
                            .selected(remote_modal_open)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2p5()
                                            .child(
                                                Icon::new(LucideIcon::Ellipsis)
                                                    .size(palette.icon(15.0))
                                                    .text_color(if remote_modal_open {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .child(
                                                inline_label(
                                                    tr(locale, "More", "更多"),
                                                    palette.fonts.sm,
                                                    palette,
                                                )
                                                .text_color(if remote_modal_open {
                                                    palette.text_primary
                                                } else {
                                                    palette.text_secondary
                                                }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .when(
                                                remote_hub_pending > 0 || remote_hub_live,
                                                |row| {
                                                    let dot_color = if remote_hub_pending > 0 {
                                                        palette.warning
                                                    } else {
                                                        palette.success
                                                    };
                                                    row.child(
                                                        div()
                                                            .size(px(6.0))
                                                            .rounded_full()
                                                            .bg(dot_color),
                                                    )
                                                },
                                            )
                                            .child(
                                                Icon::new(LucideIcon::ChevronRight)
                                                    .size(palette.controls.icon_sm)
                                                    .text_color(palette.text_muted.opacity(0.65)),
                                            ),
                                    ),
                            ),
                        )
                        .content(move |_, _, cx| {
                            let pop = cx.entity();
                            let st_remote = st_more_remote.clone();
                            let trailing = remote_trailing.clone();
                            motion::animate_popover_for(
                                style_floating_bubble(
                                    v_flex()
                                        .id("sb-more-menu")
                                        .w(px(168.0))
                                        .p(px(FLOATING_BUBBLE_PADDING))
                                        .gap(px(2.0))
                                        .child(bubble_menu_row(
                                            "sb-more-remote-access",
                                            Some(
                                                Icon::new(LucideIcon::Smartphone)
                                                    .size(pal_pop.controls.icon_sm)
                                                    .text_color(pal_pop.text_secondary)
                                                    .into_any_element(),
                                            ),
                                            tr(locale, "Remote Access", "远程访问"),
                                            trailing,
                                            None,
                                            false,
                                            None,
                                            &pal_pop,
                                            move |window, cx| {
                                                st_remote.update(cx, |s, cx| {
                                                    s.store.remote_access_modal_open = true;
                                                    cx.notify();
                                                });
                                                pop.update(cx, |p, cx| p.dismiss(window, cx));
                                            },
                                        ))
                                        .test_support(),
                                    &pal_pop,
                                ),
                                "anim-pop-sb-more",
                                Placement::Right,
                            )
                        })
                }),
        )
        // Main Scrollable Sidebar Content: Live sessions -> Pinned -> Recent -> Projects -> Archived
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .py_2()
                .gap_2()
                .overflow_y_scrollbar()
                .id("sidebar-scroll-list")
                .when(!discovered_sessions.is_empty(), |this| {
                    let total_sessions = discovered_sessions.len();
                    let extra_sessions = total_sessions.saturating_sub(4);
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
                                            .child(total_sessions.to_string()),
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
                                            .disabled(is_attached)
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
                            }))
                            .when(extra_sessions > 0, |col| {
                                col.child(
                                    div()
                                        .id("sb-live-sessions-overflow")
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(match locale {
                                            Locale::EnUs => format!("+{extra_sessions} more"),
                                            Locale::ZhCn => format!("+{extra_sessions} 个更多"),
                                        })
                                        .test_support(),
                                )
                            }),
                    )
                })
                // Pinned section (shown above Projects only when at least one pinned thread exists)
                .when(!pinned_threads.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .id("sb-group-pinned")
                            .gap(px(2.0))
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
                                let pinned_refs: Vec<&Thread> = pinned_threads.iter().collect();
                                let disambiguated = disambiguate_sibling_titles(
                                    &pinned_refs,
                                    false,
                                    locale,
                                    palette,
                                );
                                grp.child(v_flex().gap(px(1.5)).children(
                                    pinned_threads.iter().map(|thread| {
                                        render_orca_thread_row(
                                            app_state,
                                            store.active_context_menu.is_none(),
                                            cx.reduce_motion(),
                                            &rows,
                                            thread,
                                            disambiguated.get(&thread.id).map(String::as_str),
                                            store.thread_agent_backend(&thread.id),
                                            find_project(&projects, &thread.project_id),
                                            active_thread_id.as_deref() == Some(thread.id.as_str()),
                                            false,
                                            false,
                                            "pinned",
                                            timeline_scroll_y,
                                            density,
                                            locale,
                                            palette,
                                            cx,
                                        )
                                    }),
                                ))
                            }),
                    )
                })
                // Recent section (standalone / general chats, strictly outside Projects)
                .when(show_recent_section, |this| {
                    let has_standalone = !standalone_threads.is_empty();
                    let standalone_count = standalone_threads.len();
                    let hdr_group: SharedString = "sb-no-project-hdr-grp".into();
                    this.child(
                        v_flex()
                            .id("sb-no-project-grp")
                            .gap(px(2.0))
                            .child(
                                h_flex()
                                    .id("sb-no-project-hdr")
                                    .group(hdr_group.clone())
                                    .cursor_pointer()
                                    .h(palette.controls.compact_h)
                                    .px_2p5()
                                    .rounded_md()
                                    .items_center()
                                    .justify_between()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        if has_standalone {
                                            st_recent_toggle.update(cx, |s, cx| {
                                                s.store.recent_group_open =
                                                    !s.store.recent_group_open;
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .child(
                                        inline_label(
                                            tr(locale, "Recent", "最近"),
                                            palette.fonts.xs,
                                            palette,
                                        )
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .when(has_standalone, |d| {
                                                        d.opacity(0.0).group_hover(
                                                            hdr_group,
                                                            |s| s.opacity(1.0),
                                                        )
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        |_, _, cx| {
                                                            cx.stop_propagation();
                                                        },
                                                    )
                                                    .child(
                                                        row_icon_button(
                                                            "sb-no-project-new",
                                                            LucideIcon::Plus,
                                                            ControlSize::Compact,
                                                            palette,
                                                            cx,
                                                        )
                                                        .w(px(22.0))
                                                        .h(px(22.0))
                                                        .text_color(palette.text_muted)
                                                        .accessibility_label(tr(
                                                            locale,
                                                            "New general chat",
                                                            "新建普通对话",
                                                        ))
                                                        .tooltip(tr(
                                                            locale,
                                                            "New general chat",
                                                            "新建普通对话",
                                                        ))
                                                        .on_click(move |_, _, cx| {
                                                            st_standalone_new.update(cx, |s, cx| {
                                                                s.store.create_standalone_thread();
                                                                s.probe_acp_models_for_backend(
                                                                    s.store.active_agent_backend,
                                                                    false,
                                                                    cx,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    ),
                                            )
                                            .when(has_standalone, |right| {
                                                right
                                                    .child(
                                                        inline_label(
                                                            standalone_count.to_string(),
                                                            palette.fonts.micro,
                                                            palette,
                                                        )
                                                        .text_color(palette.text_muted.opacity(0.72)),
                                                    )
                                                    .child(
                                                        Icon::new(if recent_open {
                                                            LucideIcon::ChevronDown
                                                        } else {
                                                            LucideIcon::ChevronRight
                                                        })
                                                        .size(palette.icon(11.5))
                                                        .text_color(palette.text_muted.opacity(0.72)),
                                                    )
                                            }),
                                    )
                                    .test_support(),
                            )
                            .when(has_standalone && recent_open, |grp| {
                                let recent_refs: Vec<&Thread> = standalone_threads.iter().collect();
                                let disambiguated = disambiguate_sibling_titles(
                                    &recent_refs,
                                    false,
                                    locale,
                                    palette,
                                );
                                grp.child(v_flex().gap(px(1.5)).children(
                                    standalone_threads.iter().map(|thread| {
                                        render_orca_thread_row(
                                            app_state,
                                            store.active_context_menu.is_none(),
                                            cx.reduce_motion(),
                                            &rows,
                                            thread,
                                            disambiguated.get(&thread.id).map(String::as_str),
                                            store.thread_agent_backend(&thread.id),
                                            None,
                                            active_thread_id.as_deref()
                                                == Some(thread.id.as_str()),
                                            false,
                                            false,
                                            "recent",
                                            timeline_scroll_y,
                                            density,
                                            locale,
                                            palette,
                                            cx,
                                        )
                                    }),
                                ))
                            })
                            .test_support(),
                    )
                })
                // Projects section (grouped together so section header stays tightly attached to its project list)
                .child(
                    v_flex()
                        .gap(px(2.0))
                        .child(render_project_section_bar(
                            app_state,
                            &projects,
                            &thread_counts_by_proj,
                            total_project_thread_count,
                            &active_project_filter,
                            organize_mode,
                            sort_order,
                            timeline_scroll_y,
                            locale,
                            palette,
                        ))
                        .child(render_project_grouped_threads(
                            app_state,
                            &rows,
                            &projects,
                            &project_threads,
                            &active_project_filter,
                            organize_mode,
                            sort_order,
                            &expanded_project_lists,
                            active_thread_id.as_deref(),
                            &query,
                            timeline_scroll_y,
                            density,
                            locale,
                            palette,
                            cx,
                        )),
                )
                // Collapsible Archived section (only shown when archived threads exist)
                .when(!archived_threads.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .id("sb-group-archived")
                            .pt_2()
                            .mt_1()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .gap(px(2.0))
                            .child(render_collapsible_group_header(
                                "sb-archived-toggle",
                                tr(locale, "Archived", "已归档"),
                                archived_threads.len(),
                                archived_open,
                                palette,
                                move |cx| {
                                    st_archived_toggle.update(cx, |s, cx| {
                                        s.store.archived_group_open = !s.store.archived_group_open;
                                        cx.notify();
                                    });
                                },
                            ))
                            .when(archived_open, |grp| {
                                let archived_refs: Vec<&Thread> = archived_threads.iter().collect();
                                let disambiguated = disambiguate_sibling_titles(
                                    &archived_refs,
                                    false,
                                    locale,
                                    palette,
                                );
                                grp.child(v_flex().gap(px(1.5)).children(
                                    archived_threads.iter().map(|thread| {
                                        render_orca_thread_row(
                                            app_state,
                                            store.active_context_menu.is_none(),
                                            cx.reduce_motion(),
                                            &rows,
                                            thread,
                                            disambiguated.get(&thread.id).map(String::as_str),
                                            store.thread_agent_backend(&thread.id),
                                            find_project(&projects, &thread.project_id),
                                            active_thread_id.as_deref() == Some(thread.id.as_str()),
                                            active_project_filter.is_none(),
                                            false,
                                            "archived",
                                            timeline_scroll_y,
                                            density,
                                            locale,
                                            palette,
                                            cx,
                                        )
                                    }),
                                ))
                            })
                            .test_support(),
                    )
                }),
        )
        // Sidebar Footer: Settings (full-width row)
        .child(
            div()
                .mx_2()
                .py_2()
                .border_t_1()
                .border_color(palette.border_subtle.opacity(0.65))
                .child(
                    h_flex()
                        .id("rail-mode-Settings")
                        .role(gpui_kit::Role::Button)
                        .aria_label(t(locale, UiText::ModeSettings))
                        .cursor_pointer()
                        .w_full()
                        .min_w_0()
                        .h(palette.controls.default_h)
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(palette.controls.radius_md)
                        .bg(if active_mode == PrimaryMode::Settings {
                            palette.bg_row_active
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
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2p5()
                                .min_w_0()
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
                                    inline_label(
                                        t(locale, UiText::ModeSettings),
                                        palette.fonts.sm,
                                        palette,
                                    )
                                    .font_weight(if active_mode == PrimaryMode::Settings {
                                        gpui_kit::FontWeight::MEDIUM
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(if active_mode == PrimaryMode::Settings {
                                        palette.text_primary
                                    } else {
                                        palette.text_secondary
                                    }),
                                ),
                        )
                        .when(show_shortcuts, |row| {
                            row.child(
                                sidebar_shortcut("sb-shortcut-settings", settings_shortcut, palette),
                            )
                        })
                        .test_support(),
                ),
        )
        .into_any_element()
}

fn sidebar_shortcut(
    id: &'static str,
    label: impl Into<SharedString>,
    palette: &DesktopPalette,
) -> impl IntoElement {
    inline_label(label, palette.fonts.micro, palette)
        .id(id)
        .flex_shrink_0()
        .text_color(palette.text_muted)
        .test_support()
}

fn find_project<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.id == id)
}

fn render_collapsible_group_header(
    id: &'static str,
    label: &str,
    count: usize,
    expanded: bool,
    palette: &DesktopPalette,
    on_toggle: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .cursor_pointer()
        .h(palette.controls.compact_h)
        .px_2p5()
        .rounded_md()
        .items_center()
        .justify_between()
        .hover(|s| s.bg(palette.bg_row_hover))
        .on_click(move |_, _, cx| on_toggle(cx))
        .child(
            inline_label(label.to_owned(), palette.fonts.xs, palette)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_muted),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    inline_label(count.to_string(), palette.fonts.micro, palette)
                        .text_color(palette.text_muted.opacity(0.72)),
                )
                .child(
                    Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(palette.icon(11.5))
                    .text_color(palette.text_muted.opacity(0.72)),
                ),
        )
        .test_support()
}

