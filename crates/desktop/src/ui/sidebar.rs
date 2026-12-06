use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};

use crate::domain::{Project, RightDockTab, SessionStatus, SidebarViewMode, Thread, ToastLevel};
use crate::i18n::{UiText, t};
use crate::state::AppState;
use crate::theme::{T3Palette, apply_t3_theme};
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

/// Clean folder icon for project headers and breadcrumbs.
pub fn project_folder_icon(open: bool, palette: &T3Palette) -> Icon {
    Icon::new(if open {
        LucideIcon::FolderOpen
    } else {
        LucideIcon::Folder
    })
    .size(palette.icon(14.0))
    .text_color(palette.text_secondary)
}

/// Mac T3 Code-inspired full-height Sidebar (Images 3, 5, 6, 7):
/// - Top `48px` chrome: `[Collapse] T3 Code  [←] [→]`
/// - Second row: borderless `🔍 Search` + `[View Mode Toggle]` + `[New Thread]`
/// - Card-based Workbench (Active / Working / Settled) OR Projects tree toggle
/// - Minimal horizontal icon-only footer bar (`Settings`, `Git`, `Welcome`, `Dev`, `Theme`)
pub fn render_sidebar(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let rail_open = store.rail_open;
    let radii = window_corner_radii(window, cx);
    let query = store.sidebar_search.trim().to_ascii_lowercase();
    let view_mode = store.sidebar_view_mode;
    let active_thread_id = store.active_thread_id.clone();
    let settled_open = store.settled_shelf_open;
    let can_back = store.can_navigate_back();
    let can_fwd = store.can_navigate_forward();
    let theme_mode = store.config.theme_mode;
    let dev_open = store.right_dock_open && store.right_dock_tab == RightDockTab::DevPanel;
    let show_dev_tools = store.config.show_developer_tools || dev_open;
    let discovered_sessions = store.discovered_sessions.clone();
    let attached_sid = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());

    let projects = store.projects.clone();
    let matching_threads: Vec<Thread> = store
        .threads
        .iter()
        .filter(|t| {
            query.is_empty()
                || t.title.to_ascii_lowercase().contains(&query)
                || t.workspace_strategy
                    .short_badge()
                    .to_ascii_lowercase()
                    .contains(&query)
        })
        .cloned()
        .collect();

    let working_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|t| t.status.is_active_work() || t.status.needs_attention())
        .cloned()
        .collect();
    let active_inbox: Vec<Thread> = matching_threads
        .iter()
        .filter(|t| !t.status.is_active_work() && !t.status.needs_attention() && t.status != SessionStatus::Completed)
        .cloned()
        .collect();
    let settled_threads: Vec<Thread> = matching_threads
        .iter()
        .filter(|t| t.status == SessionStatus::Completed)
        .cloned()
        .collect();

    let st_collapse = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_open_proj = app_state.clone();
    let st_mode_threads = app_state.clone();
    let st_mode_projects = app_state.clone();
    let st_new = app_state.clone();
    let st_settled_toggle = app_state.clone();
    let st_add_proj = app_state.clone();
    let st_git = app_state.clone();
    let st_welcome = app_state.clone();
    let st_dev = app_state.clone();
    let st_theme = app_state.clone();

    let unified_top = use_unified_top_titlebar();
    let collapse_tooltip = if cfg!(target_os = "macos") {
        "Hide Sidebar (⌘B)"
    } else {
        "Hide Sidebar (Ctrl+B)"
    };

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(palette.bg_sidebar)
        .when(!rail_open && !unified_top, |this| {
            this.rounded_tl(radii.top_left)
        })
        .when(!rail_open, |this| this.rounded_bl(radii.bottom_left))
        .border_r_1()
        .border_color(palette.border_subtle)
        // Row 1: 48px draggable Workspace Header + Collapse + History Back/Forward
        // (omitted when unified full-width TitleBar hosts these controls on macOS).
        .when(!unified_top, |this| {
            this.child(
                WindowDragHeader::new("sidebar-top-drag")
                    .h(px(48.0))
                    .w_full()
                    .flex()
                    .flex_row()
                    .px_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("sb-collapse")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(LucideIcon::PanelLeftClose))
                                    .tooltip(collapse_tooltip)
                                    .on_click(move |_, _, cx| {
                                        st_collapse.update(cx, |s, cx| {
                                            s.store.sidebar_open = false;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(13.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(t(locale, UiText::ModeWorkspace)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                Button::new("sb-nav-back")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(LucideIcon::ArrowLeft))
                                    .tooltip("Previous thread")
                                    .text_color(if can_back {
                                        palette.text_secondary
                                    } else {
                                        palette.border_focus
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
                                    .small()
                                    .icon(Icon::new(LucideIcon::ArrowRight))
                                    .tooltip("Next thread")
                                    .text_color(if can_fwd {
                                        palette.text_secondary
                                    } else {
                                        palette.border_focus
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_fwd.update(cx, |s, cx| {
                                            s.store.navigate_forward();
                                            cx.notify();
                                        });
                                    }),
                            ),
                    ),
            )
        })
        // Row 2: Borderless minimal Search row + Add Project + New Thread
        .child(
            h_flex()
                .when(unified_top, gpui_kit::Styled::pt_2)
                .px_2p5()
                .pb_1p5()
                .items_center()
                .gap_1()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .rounded_md()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .child(
                            Icon::new(LucideIcon::Search)
                                .size(palette.icon(13.0))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(search_input).small().appearance(false)),
                        ),
                )
                .child(
                    Button::new("sb-open-project")
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::FolderPlus))
                        .tooltip("Add Project (Ctrl+K)")
                        .on_click(move |_, _, cx| {
                            st_open_proj.update(cx, |s, cx| {
                                s.store.command_palette_open = true;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Button::new("sb-new-thread")
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::SquarePen))
                        .tooltip("New Thread (Ctrl+N)")
                        .on_click(move |_, _, cx| {
                            st_new.update(cx, |s, cx| {
                                s.store.create_thread(None, None);
                                cx.notify();
                            });
                        }),
                ),
        )
        // Row 3: Explicit segmented view switcher (Threads vs Projects)
        .child(
            h_flex()
                .mx_2p5()
                .mb_2()
                .p_0p5()
                .gap_0p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .id("sb-tab-threads")
                        .cursor_pointer()
                        .flex_1()
                        .h(px(28.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .bg(if view_mode == SidebarViewMode::Workbench {
                            palette.bg_surface_elevated
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if view_mode != SidebarViewMode::Workbench {
                                s.bg(palette.bg_row_hover)
                            } else {
                                s
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_mode_threads.update(cx, |s, cx| {
                                s.store.sidebar_view_mode = SidebarViewMode::Workbench;
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::List)
                                .size(palette.icon(13.5))
                                .text_color(if view_mode == SidebarViewMode::Workbench {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(if view_mode == SidebarViewMode::Workbench {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if view_mode == SidebarViewMode::Workbench {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .child(t(locale, UiText::SidebarThreads)),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("sb-tab-projects")
                        .cursor_pointer()
                        .flex_1()
                        .h(px(28.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .bg(if view_mode == SidebarViewMode::Projects {
                            palette.bg_surface_elevated
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            if view_mode != SidebarViewMode::Projects {
                                s.bg(palette.bg_row_hover)
                            } else {
                                s
                            }
                        })
                        .on_click(move |_, _, cx| {
                            st_mode_projects.update(cx, |s, cx| {
                                s.store.sidebar_view_mode = SidebarViewMode::Projects;
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(if view_mode == SidebarViewMode::Projects {
                                LucideIcon::FolderOpen
                            } else {
                                LucideIcon::Folder
                            })
                            .size(palette.icon(13.5))
                            .text_color(if view_mode == SidebarViewMode::Projects {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(if view_mode == SidebarViewMode::Projects {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if view_mode == SidebarViewMode::Projects {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                })
                                .child(t(locale, UiText::SidebarProjects)),
                        )
                        .test_support(),
                ),
        )
        // Main Scrollable Body (Workbench Cards OR Projects Tree)
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .py_1()
                .gap_2p5()
                .overflow_y_scrollbar()
                .id("sidebar-scroll-list")
                .when(!discovered_sessions.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .px_1p5()
                            .pb_2()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child("Live sessions"),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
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
                                            .text_size(palette.fs(11.0))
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
                            .child("No threads yet"),
                    )
                })
                // Workbench Card View (Images 5, 6, 7)
                .when(
                    view_mode == SidebarViewMode::Workbench && !matching_threads.is_empty(),
                    |this| {
                        this.children(active_inbox.iter().map(|thread| {
                            render_workbench_card(
                                app_state,
                                thread,
                                find_project(&projects, &thread.project_id),
                                true,
                                active_thread_id.as_deref() == Some(thread.id.as_str()),
                                "inbox",
                                palette,
                            )
                        }))
                        // Working / Attention shelf (Image 6)
                        .when(!working_threads.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .pt_2()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .px_1p5()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.0))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_muted)
                                                    .child("Working"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.0))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("{} ›", working_threads.len())),
                                            ),
                                    )
                                    .children(working_threads.iter().map(|thread| {
                                        render_workbench_card(
                                            app_state,
                                            thread,
                                            find_project(&projects, &thread.project_id),
                                            true,
                                            active_thread_id.as_deref() == Some(thread.id.as_str()),
                                            "working",
                                            palette,
                                        )
                                    })),
                            )
                        })
                        // Settled collapsible shelf (Images 6 & 7)
                        .child(
                            v_flex()
                                .pt_2()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .id("sb-settled-toggle")
                                        .cursor_pointer()
                                        .px_1p5()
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
                                                .text_size(palette.fs(11.0))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_muted)
                                                .child("Settled"),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(11.0))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{} {}",
                                                    settled_threads.len(),
                                                    if settled_open { "⌄" } else { "›" }
                                                )),
                                        ),
                                )
                                .when(settled_open, |shelf| {
                                    shelf.children(settled_threads.iter().map(|thread| {
                                        render_workbench_card(
                                            app_state,
                                            thread,
                                            find_project(&projects, &thread.project_id),
                                            true,
                                            active_thread_id.as_deref() == Some(thread.id.as_str()),
                                            "settled",
                                            palette,
                                        )
                                    }))
                                }),
                        )
                    },
                )
                // Projects Tree View (alternative grouping)
                .when(view_mode == SidebarViewMode::Projects, |this| {
                    this.child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .px_2()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fs(10.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::SidebarProjects)),
                                    )
                                    .child(
                                        div()
                                            .id("sb-add-project")
                                            .cursor_pointer()
                                            .size(px(28.0))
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
                                                    .size(palette.icon(13.0))
                                                    .text_color(palette.text_muted),
                                            ),
                                    ),
                            )
                            .children(projects.iter().map(|project| {
                                let proj_threads: Vec<&Thread> = matching_threads
                                    .iter()
                                    .filter(|t| t.project_id == project.id)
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
                                                    .size(px(28.0))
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
                                                            .size(palette.icon(13.0))
                                                            .text_color(palette.text_muted),
                                                    ),
                                            ),
                                    )
                                    .when(!project.collapsed, |col| {
                                        col.child(v_flex().pl_1().gap_1().children(
                                            proj_threads.into_iter().map(|thread| {
                                                render_workbench_card(
                                                    app_state,
                                                    thread,
                                                    Some(project),
                                                    false,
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
        // Minimal Horizontal Icon-Only Footer Bar (Images 3, 5, 6, 7)
        .child(
            h_flex()
                .h(px(44.0))
                .px_2p5()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            h_flex()
                                .id("sb-ic-git")
                                .cursor_pointer()
                                .size(px(28.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_git.update(cx, |s, cx| {
                                        s.store.git_modal_open = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::GitPullRequest)
                                        .size(palette.icon(15.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id("sb-ic-welcome")
                                .cursor_pointer()
                                .size(px(28.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_welcome.update(cx, |s, cx| {
                                        s.store.onboarding_open = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Sparkles)
                                        .size(palette.icon(15.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .when(show_dev_tools, |row| {
                            row.child(
                                h_flex()
                                    .id("sb-ic-dev")
                                    .cursor_pointer()
                                    .size(px(28.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        st_dev.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::DevPanel);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Activity)
                                            .size(palette.icon(15.5))
                                            .text_color(if dev_open {
                                                palette.warning
                                            } else {
                                                palette.text_muted
                                            }),
                                    ),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .id("sb-ic-theme")
                        .cursor_pointer()
                        .size(px(28.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(format!(
                                "Theme: {} (click to switch)",
                                theme_mode.label()
                            ))
                            .build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let next = st_theme.update(cx, |s, cx| {
                                s.store.toggle_theme();
                                let m = s.store.config.theme_mode;
                                cx.notify();
                                m
                            });
                            apply_t3_theme(next, cx);
                        })
                        .child(
                            Icon::new(if palette.is_dark {
                                LucideIcon::Sun
                            } else {
                                LucideIcon::Moon
                            })
                            .size(palette.icon(15.5))
                            .text_color(palette.text_muted),
                        )
                        .test_support(),
                ),
        )
}

fn find_project<'a>(projects: &'a [Project], id: &str) -> Option<&'a Project> {
    projects.iter().find(|p| p.id == id)
}

/// Minimal sidebar thread status indicator:
/// - Executing (`is_active_work`): animated loading spinner; swaps to Pause button on card hover
/// - Error (`SessionStatus::Error`): red dot
/// - Unread (`thread.unread`): blue dot
/// - Otherwise: quiet muted relative timestamp
fn render_thread_status(
    app_state: &Entity<AppState>,
    thread: &Thread,
    prefix: &str,
    card_group: &SharedString,
    palette: &T3Palette,
) -> gpui_kit::AnyElement {
    use gpui_kit::IntoElement as _;

    if thread.status.is_active_work() {
        let tid = thread.id.clone();
        let st_pause = app_state.clone();
        let grp = card_group.clone();
        div()
            .relative()
            .size(px(24.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id(ElementId::Name(
                        format!("sb-spin-{prefix}-{}", thread.id).into(),
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .group_hover(grp.clone(), |s| s.opacity(0.0))
                    .child(Spinner::new().small().color(palette.accent)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.0)
                    .group_hover(grp, |s| s.opacity(1.0))
                    .child(
                        Button::new(ElementId::Name(
                            format!("sb-pause-{prefix}-{}", thread.id).into(),
                        ))
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::Pause))
                        .tooltip("Pause execution")
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let id = tid.clone();
                            st_pause.update(cx, |s, cx| {
                                s.store.stop_thread(&id);
                                cx.notify();
                            });
                        }),
                    ),
            )
            .into_any_element()
    } else if thread.status == SessionStatus::Error {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(16.0))
            .child(div().size(px(7.0)).rounded_full().bg(palette.danger))
            .into_any_element()
    } else if thread.unread {
        h_flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(16.0))
            .child(div().size(px(7.0)).rounded_full().bg(palette.accent))
            .into_any_element()
    } else {
        h_flex()
            .flex_shrink_0()
            .child(
                div()
                    .text_size(palette.fs(10.5))
                    .text_color(palette.text_muted)
                    .child(thread.updated_at.clone()),
            )
            .into_any_element()
    }
}

/// Thread Card used in Workbench view (with folder label) and Projects Tree view (compact, without duplicate folder header).
fn render_workbench_card(
    app_state: &Entity<AppState>,
    thread: &Thread,
    project: Option<&Project>,
    show_project_header: bool,
    is_active: bool,
    prefix: &str,
    palette: &T3Palette,
) -> impl IntoElement {
    let tid = thread.id.clone();
    let tid_mid = thread.id.clone();
    let tid_open = thread.id.clone();
    let tid_pin = thread.id.clone();
    let tid_del = thread.id.clone();
    let title_copy = thread.title.clone();
    let is_pinned = thread.pinned;
    let st_sel = app_state.clone();
    let st_mid = app_state.clone();
    let st_ctx = app_state.clone();
    let proj_name = project
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "workspace".into());
    let card_group: SharedString = format!("wb-card-grp-{prefix}-{}", thread.id).into();

    v_flex()
        .id(ElementId::Name(format!("wb-card-{prefix}-{}", thread.id).into()))
        .group(card_group.clone())
        .cursor_pointer()
        .w_full()
        .p_2p5()
        .gap_1()
        .rounded_xl()
        .bg(if is_active {
            palette.bg_surface_elevated
        } else {
            gpui_kit::transparent_black()
        })
        .border_1()
        .border_color(if is_active {
            palette.border_focus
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
        // Workbench mode: show Folder + Project + Status/Time row above thread title.
        // Projects tree mode: omit redundant project header and place Status/Time inline with thread title.
        .when(show_project_header, |card| {
            card.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .overflow_hidden()
                            .child(
                                Icon::new(LucideIcon::Folder)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(11.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(proj_name),
                            ),
                    )
                    .child(render_thread_status(
                        app_state,
                        thread,
                        prefix,
                        &card_group,
                        palette,
                    )),
            )
            .child(
                div()
                    .text_size(palette.fonts.xs)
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
        })
        .when(!show_project_header, |card| {
            card.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.fonts.xs)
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
                    .child(render_thread_status(
                        app_state,
                        thread,
                        prefix,
                        &card_group,
                        palette,
                    )),
            )
        })
        // Line 3: Worktree / Host + Model micro-badge
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .overflow_hidden()
                        .child(
                            Icon::new(LucideIcon::Monitor)
                                .size(palette.icon(10.5))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(thread.workspace_strategy.short_badge()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .when(thread.diff_added > 0 || thread.diff_removed > 0, |row| {
                            row.child(
                                div()
                                    .text_size(palette.fs(10.0))
                                    .text_color(palette.diff_add_fg)
                                    .child(format!("+{}", thread.diff_added)),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(10.0))
                                    .text_color(palette.diff_del_fg)
                                    .child(format!("-{}", thread.diff_removed)),
                            )
                        })
                        .child(
                            Icon::new(LucideIcon::Bot)
                                .size(palette.icon(11.0))
                                .text_color(palette.text_muted),
                        ),
                ),
        )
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
