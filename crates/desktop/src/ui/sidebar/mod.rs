use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex, window_corner_radii};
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
use crate::ui::popover::FloatingPopover;
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

mod header;
mod more;
mod rail;
mod project_groups;
mod settings_sidebar;
mod thread_context_menu;
mod thread_row;
mod title_elide;
mod visible_rows;
use visible_rows::SidebarRows;
pub(crate) use thread_row::format_sidebar_age;
use project_groups::{render_project_grouped_threads, render_sidebar_toolbar};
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

pub(crate) const SETTINGS_WIDTH: f32 = 264.0;
const RAIL_WIDTH: f32 = 60.0;
pub(crate) const WORKSPACE_MIN: f32 = RAIL_WIDTH + 210.0;
pub(crate) const WORKSPACE_MAX: f32 = RAIL_WIDTH + 380.0;

pub(crate) fn settings_navigation(mode: PrimaryMode) -> bool {
    matches!(mode, PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations)
}

/// Shared by the split and every content-width calculation. Legacy single-column
/// defaults predate the rail and did not track user resizing.
pub(crate) fn sidebar_width(store: &crate::state::DesktopStore) -> f32 {
    if !store.sidebar_open {
        0.0
    } else if settings_navigation(store.primary_mode) {
        SETTINGS_WIDTH
    } else if store.config.sidebar_width < WORKSPACE_MIN || !store.config.sidebar_width.is_finite() {
        crate::infra::config::SIDEBAR_WIDTH_DEFAULT
    } else {
        store.config.sidebar_width.min(WORKSPACE_MAX)
    }
}

/// Owned by the shell so unmounting either list never discards its scroll offset.
#[derive(Default)]
pub(crate) struct SidebarScroll {
    home: gpui_kit::ScrollHandle,
    projects: gpui_kit::ScrollHandle,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_sidebar(
    app_state: &Entity<AppState>,
    settings_search_input: &Entity<InputState>,
    scroll: &SidebarScroll,
    open_settings: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    if settings_navigation(app_state.read(cx).store.primary_mode) {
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
    let has_live_sessions = !store.discovered_sessions.is_empty();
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

    let home = organize_mode == crate::domain::SidebarOrganizeMode::ChronologicalList;
    let mut pinned_threads = Vec::new();
    let mut inbox = Vec::new();
    let mut standalone_threads = Vec::new();
    let mut project_threads = Vec::new();
    let mut archived_threads = Vec::new();
    // Pins get their own section on Home, and stay in their folder in Projects.
    for thread in matching_threads {
        if thread.archived {
            archived_threads.push(thread);
        } else if home && thread.pinned {
            pinned_threads.push(thread);
        } else if !home && find_project(&projects, &thread.project_id).is_none() {
            standalone_threads.push(thread);
        } else if home && !crate::domain::SidebarFilter::Done.matches(sidebar_status(store, &thread)) {
            inbox.push(thread);
        } else {
            project_threads.push(thread);
        }
    }
    pinned_threads.sort_by(|a, b| {
        b.pinned_at_ms
            .cmp(&a.pinned_at_ms)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    let sort_key = |th: &Thread| std::cmp::Reverse(project_groups::thread_sort_timestamp(th, sort_order));
    standalone_threads.sort_by_key(|th| (project_groups::pin_order(th), sort_key(th)));
    inbox.sort_by_key(sort_key);
    archived_threads.sort_by(|a, b| {
        b.archived_at_ms
            .cmp(&a.archived_at_ms)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    let st_pinned_toggle = app_state.clone();
    let st_inbox = app_state.clone();
    let st_resolved = app_state.clone();
    let st_recent_toggle = app_state.clone();
    let st_standalone_new = app_state.clone();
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
    let show_recent_section = !home && active_project_filter.is_none() && !standalone_threads.is_empty();
    let mut list_palette = *palette;
    if palette.is_dark {
        list_palette.bg_sidebar = palette.bg_surface;
        list_palette.bg_row_hover = palette.bg_surface_elevated;
    }
    let palette = &list_palette;
    let flat_rows = |threads: &[Thread], subtitle: bool, prefix: &str| {
        let siblings = threads.iter().collect::<Vec<_>>();
        let titles = disambiguate_sibling_titles(&siblings, sidebar_width(store) - RAIL_WIDTH, false, locale, palette);
        v_flex().gap(px(1.5)).children(threads.iter().map(|thread| {
            render_orca_thread_row(
                app_state,
                store.active_context_menu.is_none(),
                cx.reduce_motion(),
                &rows,
                thread,
                titles.get(&thread.id).map(String::as_str),
                store.thread_agent_backend(&thread.id),
                find_project(&projects, &thread.project_id),
                active_thread_id.as_deref() == Some(thread.id.as_str()),
                subtitle,
                false,
                if thread.pinned && !thread.archived { "pinned" } else { prefix },
                timeline_scroll_y,
                density,
                locale,
                palette,
                cx,
            )
        }))
    };
    let archive = || {
        let st_archived_toggle = app_state.clone();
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
                grp.child(flat_rows(&archived_threads, home, "archived"))
            })
            .test_support()
    };
    let live_sessions = || render_live_sessions(app_state, &store.discovered_sessions, attached_sid.as_deref(), locale, palette);
    let toolbar = render_sidebar_toolbar(
        app_state,
        &projects,
        &thread_counts_by_proj,
        total_project_thread_count,
        &active_project_filter,
        sort_order,
        timeline_scroll_y,
        locale,
        palette,
    );
    let list_scroll = if home { &scroll.home } else { &scroll.projects };
    let scroll_area = v_flex()
        .id("sidebar-scroll-list")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(list_scroll)
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .px_2()
                .py_2()
                .gap(px(if home { 24.0 } else { 8.0 }))
                .when(!home && has_live_sessions, |list| list.child(live_sessions()))
                .when(home, |this| {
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
                                if pinned_threads.is_empty() {
                                    grp.child(empty_group(tr(locale, "No pinned chats", "暂无置顶对话"), palette))
                                } else {
                                    grp.child(flat_rows(&pinned_threads, true, "pinned"))
                                }
                            })
                            .test_support(),
                    )
                })
                .when(home, |this| {
                    this.child(
                        v_flex()
                            .id("sb-group-inbox")
                            .gap(px(2.0))
                            .child(render_collapsible_group_header(
                                "sb-inbox-toggle",
                                tr(locale, "Inbox", "待处理"),
                                inbox.len() + store.discovered_sessions.len(),
                                store.inbox_group_open,
                                palette,
                                move |cx| {
                                    st_inbox.update(cx, |s, cx| {
                                        s.store.inbox_group_open = !s.store.inbox_group_open;
                                        cx.notify();
                                    });
                                },
                            ))
                            .when(store.inbox_group_open, |grp| {
                                grp.when(has_live_sessions, |grp| grp.child(live_sessions()))
                                    .when(inbox.is_empty() && !has_live_sessions, |grp| {
                                        grp.child(empty_group(tr(locale, "All caught up", "暂无待处理对话"), palette))
                                    })
                                    .when(!inbox.is_empty(), |grp| {
                                        grp.child(flat_rows(&inbox, true, "recent"))
                                    })
                            })
                            .test_support(),
                    )
                })
                // Standalone chats are already mixed into Home, but need a
                // dedicated section above the project folders in Projects.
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
                                grp.child(flat_rows(&standalone_threads, false, "recent"))
                            })
                            .test_support(),
                    )
                })
                .child(
                    v_flex()
                        .id("sb-thread-section")
                        .gap(px(2.0))
                        .when(home, |grp| {
                            grp.child(render_collapsible_group_header(
                                "sb-resolved-toggle",
                                tr(locale, "Resolved", "已解决"),
                                project_threads.len(),
                                store.resolved_group_open,
                                palette,
                                move |cx| {
                                    st_resolved.update(cx, |s, cx| {
                                        s.store.resolved_group_open = !s.store.resolved_group_open;
                                        cx.notify();
                                    });
                                },
                            ))
                        })
                        .when(!home || store.resolved_group_open, |grp| {
                            grp.child(render_project_grouped_threads(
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
                            ))
                        })
                        .when(home && store.resolved_group_open && !archived_threads.is_empty(), |grp| {
                            grp.child(archive())
                        })
                        .test_support(),
                )
                .when(!home && !archived_threads.is_empty(), |list| list.child(archive())),
        )
        .test_support();

    let list = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(palette.bg_sidebar)
        .child(header::render_header(app_state, palette, cx))
        .child(div().flex_shrink_0().px_2().pb_1().child(toolbar))
        .child(
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(scroll_area)
                .vertical_scrollbar(list_scroll),
        );

    h_flex()
        .size_full()
        .min_h_0()
        .items_stretch()
        .overflow_hidden()
        .when(!use_unified_top_titlebar(), |this| this.rounded_tl(radii.top_left))
        .rounded_bl(radii.bottom_left)
        .child(rail::render_rail(app_state, open_settings, timeline_scroll_y, palette, window, cx))
        .child(list)
        .into_any_element()
}

fn render_live_sessions(
    app_state: &Entity<AppState>,
    discovered_sessions: &[qioqio_daemon::HostedSessionRecord],
    attached_sid: Option<&str>,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let total_sessions = discovered_sessions.len();
    let extra_sessions = total_sessions.saturating_sub(4);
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
        .children(discovered_sessions.iter().take(4).map(|sess| {
            let is_attached =
                attached_sid == Some(sess.session_id.as_str());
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
        })
}

fn empty_group(label: &'static str, palette: &DesktopPalette) -> impl IntoElement {
    inline_label(label, palette.fonts.xs, palette)
        .px_2p5()
        .py_1()
        .text_color(palette.text_muted)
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
        .role(gpui_kit::Role::Button)
        .aria_label(label.to_owned())
        .aria_expanded(expanded)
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

