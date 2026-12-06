use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    img, px,
};

use crate::domain::{Project, SessionStatus, SidebarViewMode, Thread, ToastLevel};
use crate::i18n::{UiText, t};
use crate::state::{AppState, PrimaryMode};
use crate::theme::T3Palette;
use crate::ui::motion;
use crate::ui::rail::brand_logo_path;
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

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
/// - Collapsible Search input + `Threads / Projects` toggle + `Add Project`
/// - Borderless `32px` single-line thread rows with smooth hover & pulsing active dot
pub fn render_sidebar(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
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
    let view_mode = store.sidebar_view_mode;
    let active_thread_id = store.active_thread_id.clone();
    let settled_open = store.settled_shelf_open;
    let can_back = store.can_navigate_back();
    let can_fwd = store.can_navigate_forward();
    let discovered_sessions = store.discovered_sessions.clone();
    let attached_sid = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());

    let projects = store.projects.clone();
    let matching_threads: Vec<Thread> = store
        .threads
        .iter()
        .filter(|th| {
            query.is_empty()
                || th.title.to_ascii_lowercase().contains(&query)
                || th
                    .workspace_strategy
                    .short_badge()
                    .to_ascii_lowercase()
                    .contains(&query)
        })
        .cloned()
        .collect();

    let working_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| th.status.is_active_work() || th.status.needs_attention())
        .cloned()
        .collect();
    let active_inbox: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| {
            !th.status.is_active_work()
                && !th.status.needs_attention()
                && th.status != SessionStatus::Completed
        })
        .cloned()
        .collect();
    let settled_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|th| th.status == SessionStatus::Completed)
        .cloned()
        .collect();

    let st_ws = app_state.clone();
    let st_collapse = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new = app_state.clone();
    let st_res = app_state.clone();
    let st_int = app_state.clone();
    let st_open_proj = app_state.clone();
    let st_search_toggle = app_state.clone();
    let st_mode_threads = app_state.clone();
    let st_mode_projects = app_state.clone();
    let st_settled_toggle = app_state.clone();
    let st_add_proj = app_state.clone();

    let unified_top = use_unified_top_titlebar();
    let collapse_tooltip = if cfg!(target_os = "macos") {
        "Hide Sidebar (⌘B)"
    } else {
        "Hide Sidebar (Ctrl+B)"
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
        // Top 44px Header (Brand + Navigation + Collapse)
        .when(!unified_top, |this| {
            this.child(
                WindowDragHeader::new("sidebar-top-drag")
                    .h(px(44.0))
                    .w_full()
                    .flex()
                    .flex_row()
                    .px_3()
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
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(img(logo_path).size(px(22.0))),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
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
                                Button::new("sb-nav-back")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::ArrowLeft))
                                    .tooltip("Previous thread")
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
                                Button::new("sb-nav-fwd")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::ArrowRight))
                                    .tooltip("Next thread")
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
                                Button::new("sb-collapse")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::PanelLeftClose))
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
        // Orca Compact Quick-Nav (New Thread / Providers & Models / Agents & Skills)
        .child(
            v_flex()
                .px_2()
                .pt_1()
                .pb_2()
                .gap_0p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .id("sb-new-thread")
                        .cursor_pointer()
                        .w_full()
                        .h(px(30.0))
                        .px_2()
                        .rounded_md()
                        .items_center()
                        .justify_between()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_new.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Workspace;
                                s.store.create_thread(None, None);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(LucideIcon::SquarePen)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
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
                        .h(px(30.0))
                        .px_2()
                        .rounded_md()
                        .items_center()
                        .gap_2()
                        .bg(if active_mode == PrimaryMode::Resources {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if active_mode == PrimaryMode::Resources {
                                s
                            } else {
                                s.bg(palette.bg_row_hover)
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_res.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Resources;
                                s.scan_local_credentials(cx);
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_providers(cx);
                                    s.refresh_gateway_control(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Cpu)
                                .size(palette.icon(13.5))
                                .text_color(if active_mode == PrimaryMode::Resources {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .text_color(if active_mode == PrimaryMode::Resources {
                                    palette.text_primary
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
                        .h(px(30.0))
                        .px_2()
                        .rounded_md()
                        .items_center()
                        .gap_2()
                        .bg(if active_mode == PrimaryMode::Integrations {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if active_mode == PrimaryMode::Integrations {
                                s
                            } else {
                                s.bg(palette.bg_row_hover)
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_int.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Integrations;
                                if s.store.http_client.gateway_config().is_some() {
                                    s.refresh_gateway_integrations(cx);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Blocks)
                                .size(palette.icon(13.5))
                                .text_color(if active_mode == PrimaryMode::Integrations {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .text_color(if active_mode == PrimaryMode::Integrations {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                })
                                .truncate()
                                .child(t(locale, UiText::SidebarNavAgents)),
                        )
                        .test_support(),
                ),
        )
        // Compact section bar: Threads | Projects pill + Search & Add Project icon actions
        .child(
            h_flex()
                .px_2p5()
                .pt_2()
                .pb_1()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    h_flex()
                        .p(px(2.0))
                        .gap_0p5()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .child(
                            div()
                                .id("sb-tab-threads")
                                .cursor_pointer()
                                .px_2()
                                .py(px(3.0))
                                .rounded_sm()
                                .text_size(palette.fonts.micro)
                                .font_weight(if view_mode == SidebarViewMode::Workbench {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .bg(if view_mode == SidebarViewMode::Workbench {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .text_color(if view_mode == SidebarViewMode::Workbench {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    st_mode_threads.update(cx, |s, cx| {
                                        s.store.sidebar_view_mode = SidebarViewMode::Workbench;
                                        cx.notify();
                                    });
                                })
                                .child(t(locale, UiText::SidebarThreads))
                                .test_support(),
                        )
                        .child(
                            div()
                                .id("sb-tab-projects")
                                .cursor_pointer()
                                .px_2()
                                .py(px(3.0))
                                .rounded_sm()
                                .text_size(palette.fonts.micro)
                                .font_weight(if view_mode == SidebarViewMode::Projects {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .bg(if view_mode == SidebarViewMode::Projects {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .text_color(if view_mode == SidebarViewMode::Projects {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .on_click(move |_, _, cx| {
                                    st_mode_projects.update(cx, |s, cx| {
                                        s.store.sidebar_view_mode = SidebarViewMode::Projects;
                                        cx.notify();
                                    });
                                })
                                .child(t(locale, UiText::SidebarProjects))
                                .test_support(),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_0p5()
                        .child(
                            Button::new("sb-search-toggle")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::Search))
                                .tooltip("Filter threads")
                                .when(search_open, |b| b.bg(palette.bg_row_active))
                                .on_click(move |_, _, cx| {
                                    st_search_toggle.update(cx, |s, cx| {
                                        s.store.sidebar_search_open = !s.store.sidebar_search_open;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("sb-open-project")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::FolderPlus))
                                .tooltip("Add Project (Ctrl+K)")
                                .on_click(move |_, _, cx| {
                                    st_open_proj.update(cx, |s, cx| {
                                        s.store.command_palette_open = true;
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        // Animated expandable Search Input (only takes vertical space when toggled open)
        .when(search_open, |this| {
            this.child(motion::animate_expand_reveal(
                h_flex()
                    .mx_2p5()
                    .mb_1p5()
                    .px_2()
                    .h(px(28.0))
                    .items_center()
                    .gap_1p5()
                    .rounded_md()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        Icon::new(LucideIcon::Search)
                            .size(palette.icon(12.0))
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
                                            .child("Live sessions"),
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
                                            Button::new(ElementId::Name(
                                                format!("sb-live-attach-{}", sess.session_id)
                                                    .into(),
                                            ))
                                            .ghost()
                                            .xsmall()
                                            .label(if is_attached { "Live" } else { "Attach" })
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
                .when(
                    view_mode == SidebarViewMode::Workbench && !matching_threads.is_empty(),
                    |this| {
                        this.children(active_inbox.iter().map(|thread| {
                            render_orca_thread_row(
                                app_state,
                                thread,
                                find_project(&projects, &thread.project_id),
                                active_thread_id.as_deref() == Some(thread.id.as_str()),
                                "inbox",
                                palette,
                            )
                        }))
                        .when(!working_threads.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .pt_1p5()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .px_2()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_muted)
                                                    .child("Active"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(working_threads.len().to_string()),
                                            ),
                                    )
                                    .children(working_threads.iter().map(|thread| {
                                        render_orca_thread_row(
                                            app_state,
                                            thread,
                                            find_project(&projects, &thread.project_id),
                                            active_thread_id.as_deref() == Some(thread.id.as_str()),
                                            "working",
                                            palette,
                                        )
                                    })),
                            )
                        })
                        .when(!settled_threads.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .pt_1p5()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .id("sb-settled-toggle")
                                            .cursor_pointer()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .items_center()
                                            .justify_between()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, _, cx| {
                                                st_settled_toggle.update(cx, |s, cx| {
                                                    s.store.settled_shelf_open =
                                                        !s.store.settled_shelf_open;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_muted)
                                                    .child("Completed"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "{} {}",
                                                        settled_threads.len(),
                                                        if settled_open { "⌄" } else { "›" }
                                                    )),
                                            ),
                                    )
                                    .when(settled_open, |shelf| {
                                        shelf.child(motion::animate_expand_reveal(
                                            v_flex().gap_0p5().children(
                                                settled_threads.iter().map(|thread| {
                                                    render_orca_thread_row(
                                                        app_state,
                                                        thread,
                                                        find_project(&projects, &thread.project_id),
                                                        active_thread_id.as_deref()
                                                            == Some(thread.id.as_str()),
                                                        "settled",
                                                        palette,
                                                    )
                                                }),
                                            ),
                                            "anim-sb-settled",
                                        ))
                                    }),
                            )
                        })
                    },
                )
                .when(view_mode == SidebarViewMode::Projects, |this| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .px_2()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::SidebarProjects)),
                                    )
                                    .child(
                                        div()
                                            .id("sb-add-project")
                                            .cursor_pointer()
                                            .size(px(24.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, _, cx| {
                                                st_add_proj.update(cx, |s, cx| {
                                                    s.store.command_palette_open = true;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::Plus)
                                                    .size(palette.icon(12.5))
                                                    .text_color(palette.text_muted),
                                            ),
                                    ),
                            )
                            .children(projects.iter().map(|project| {
                                let proj_threads: Vec<&Thread> = matching_threads
                                    .iter()
                                    .filter(|th| th.project_id == project.id)
                                    .collect();
                                let pid_toggle = project.id.clone();
                                let pid_new = project.id.clone();
                                let st_t = app_state.clone();
                                let st_n = app_state.clone();

                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .px_2()
                                            .h(px(28.0))
                                            .rounded_md()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .child(
                                                h_flex()
                                                    .id(ElementId::Name(
                                                        format!("proj-hdr-{}", project.id).into(),
                                                    ))
                                                    .cursor_pointer()
                                                    .flex_1()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .overflow_hidden()
                                                    .on_click(move |_, _, cx| {
                                                        let pid = pid_toggle.clone();
                                                        st_t.update(cx, |s, cx| {
                                                            s.store.toggle_project_collapsed(&pid);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(project_folder_icon(
                                                        !project.collapsed,
                                                        palette,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.xs)
                                                            .font_weight(
                                                                gpui_kit::FontWeight::MEDIUM,
                                                            )
                                                            .text_color(palette.text_secondary)
                                                            .truncate()
                                                            .child(project.name.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("proj-add-{}", project.id).into(),
                                                    ))
                                                    .cursor_pointer()
                                                    .size(px(24.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_md()
                                                    .hover(|s| s.bg(palette.bg_row_active))
                                                    .on_click(move |_, _, cx| {
                                                        let pid = pid_new.clone();
                                                        st_n.update(cx, |s, cx| {
                                                            s.store.create_thread(Some(pid), None);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        Icon::new(LucideIcon::Plus)
                                                            .size(palette.icon(12.5))
                                                            .text_color(palette.text_muted),
                                                    ),
                                            ),
                                    )
                                    .when(!project.collapsed, |col| {
                                        col.child(v_flex().pl_2().gap_0p5().children(
                                            proj_threads.into_iter().map(|thread| {
                                                render_orca_thread_row(
                                                    app_state,
                                                    thread,
                                                    Some(project),
                                                    active_thread_id.as_deref()
                                                        == Some(thread.id.as_str()),
                                                    "proj",
                                                    palette,
                                                )
                                            }),
                                        ))
                                    })
                            })),
                    )
                }),
        )
}

fn find_project<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.id == id)
}

/// Orca-style borderless `32px` single-line thread row:
/// `[6px status dot] [truncated single-line title] [subtle timestamp]`
/// Full project, worktree strategy & diff counts appear cleanly in hover tooltip.
fn render_orca_thread_row(
    app_state: &Entity<AppState>,
    thread: &Thread,
    project: Option<&Project>,
    is_active: bool,
    prefix: &str,
    palette: &T3Palette,
) -> impl IntoElement {
    let tid = thread.id.clone();
    let tid_mid = thread.id.clone();
    let tid_open = thread.id.clone();
    let tid_pin = thread.id.clone();
    let tid_del = thread.id.clone();
    let tid_pause = thread.id.clone();
    let title_copy = thread.title.clone();
    let is_pinned = thread.pinned;
    let is_working = thread.status.is_active_work();
    let st_sel = app_state.clone();
    let st_mid = app_state.clone();
    let st_ctx = app_state.clone();
    let st_pause = app_state.clone();

    let proj_name = project
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "workspace".into());
    let strategy = thread.workspace_strategy.short_badge();
    let diff_hint = if thread.diff_added > 0 || thread.diff_removed > 0 {
        format!(" · +{} -{}", thread.diff_added, thread.diff_removed)
    } else {
        String::new()
    };
    let tooltip_text = format!("{title_copy}\n{proj_name} · {strategy}{diff_hint}");

    let dot_color = if thread.status == SessionStatus::Idle && !thread.unread {
        palette.text_muted.opacity(0.45)
    } else {
        palette.status_color(thread.status)
    };
    let row_group: SharedString = format!("wb-card-grp-{prefix}-{}", thread.id).into();

    h_flex()
        .id(ElementId::Name(format!("wb-card-{prefix}-{}", thread.id).into()))
        .group(row_group.clone())
        .cursor_pointer()
        .w_full()
        .h(px(32.0))
        .px_2()
        .gap_2()
        .items_center()
        .rounded_md()
        .bg(if is_active {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| {
            if is_active {
                s
            } else {
                s.bg(palette.bg_row_hover)
            }
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            let id = tid.clone();
            st_sel.update(cx, |s, cx| {
                s.store.select_thread(&id);
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
            let id = tid_mid.clone();
            st_mid.update(cx, |s, cx| {
                s.store.toggle_pin_thread(&id);
                cx.notify();
            });
        })
        .child(if is_working {
            motion::animate_pulse(
                div().size(px(6.0)).rounded_full().bg(dot_color),
                ElementId::Name(format!("anim-sb-dot-{prefix}-{}", thread.id).into()),
                0.35,
                1100,
            )
            .into_any_element()
        } else {
            div()
                .flex_shrink_0()
                .size(px(6.0))
                .rounded_full()
                .bg(dot_color)
                .into_any_element()
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(palette.fonts.sm)
                .font_weight(if is_active {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if is_active {
                    palette.text_primary
                } else {
                    palette.text_secondary
                })
                .truncate()
                .child(thread.title.clone()),
        )
        .child(if is_working {
            div()
                .id(ElementId::Name(format!("sb-pause-{prefix}-{}", thread.id).into()))
                .flex_shrink_0()
                .cursor_pointer()
                .opacity(0.0)
                .group_hover(row_group, |s| s.opacity(1.0))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let id = tid_pause.clone();
                    st_pause.update(cx, |s, cx| {
                        s.store.stop_thread(&id);
                        cx.notify();
                    });
                })
                .child(
                    Icon::new(LucideIcon::Pause)
                        .size(palette.icon(11.5))
                        .text_color(palette.text_muted),
                )
                .into_any_element()
        } else {
            div()
                .flex_shrink_0()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(thread.updated_at.clone())
                .into_any_element()
        })
        .test_support()
        .context_menu(move |menu, _, _| {
            let st_open = st_ctx.clone();
            let st_pin = st_ctx.clone();
            let st_copy = st_ctx.clone();
            let st_del = st_ctx.clone();
            let id_open = tid_open.clone();
            let id_pin = tid_pin.clone();
            let id_del = tid_del.clone();
            let copy_title = title_copy.clone();
            menu.item(
                PopupMenuItem::new("Open thread")
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        let id = id_open.clone();
                        st_open.update(cx, |s, cx| {
                            s.store.select_thread(&id);
                            cx.notify();
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(if is_pinned { "Unpin thread" } else { "Pin thread" })
                    .icon(Icon::new(LucideIcon::Pin))
                    .on_click(move |_, _, cx| {
                        let id = id_pin.clone();
                        st_pin.update(cx, |s, cx| {
                            s.store.toggle_pin_thread(&id);
                            cx.notify();
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Copy title")
                    .icon(Icon::new(LucideIcon::Copy))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_title.clone()));
                        st_copy.update(cx, |s, cx| {
                            s.store.push_toast(ToastLevel::Info, "Copied thread title", None);
                            cx.notify();
                        });
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Delete thread")
                    .icon(Icon::new(LucideIcon::Trash))
                    .on_click(move |_, _, cx| {
                        let id = id_del.clone();
                        st_del.update(cx, |s, cx| {
                            s.store.delete_thread(&id);
                            cx.notify();
                        });
                    }),
            )
        })
}
