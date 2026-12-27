use std::collections::{HashMap, HashSet};

use super::*;
use gpui_kit::AnimationExt as _;
use crate::domain::{ProjectId, SidebarOrganizeMode, SidebarSortOrder};
use crate::state::SettingsTab;
use crate::ui::command_palette::prompt_open_local_folder;

/// Default maximum non-pinned threads visible per project before displaying a `Show more` toggle.
pub(super) const DEFAULT_VISIBLE_THREADS_PER_PROJECT: usize = 5;

fn thread_sort_timestamp(thread: &Thread, order: SidebarSortOrder) -> i64 {
    match order {
        SidebarSortOrder::RecentlyUpdated => thread.last_activity_ms,
        SidebarSortOrder::Created => {
            if thread.created_at_ms > 0 {
                thread.created_at_ms
            } else {
                thread.last_activity_ms
            }
        }
    }
}

/// Section header row above the project-grouped / chronological thread list (Figure 2 layout):
/// Left: `项目 ⌄` (or active single-project filter)
/// Right: `[整理与排序]` (`SlidersHorizontal`) + `[+]` (Add project)
#[allow(clippy::too_many_arguments)]
pub(super) fn render_project_section_bar(
    app_state: &Entity<AppState>,
    projects: &[Project],
    thread_counts_by_proj: &HashMap<String, usize>,
    total_thread_count: usize,
    active_project_filter: &Option<ProjectId>,
    organize_mode: SidebarOrganizeMode,
    sort_order: SidebarSortOrder,
    timeline_scroll_y: f32,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let proj_menu_items = projects.to_vec();
    let active_pid_menu = active_project_filter.clone();
    let counts_map = thread_counts_by_proj.clone();
    let st_proj_menu = app_state.clone();
    let pal_pop = *palette;

    let trigger_label = active_project_filter
        .as_deref()
        .and_then(|pid| find_project(projects, pid))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "Projects", "项目").to_owned());

    let proj_popover = FloatingPopover::new("sb-project-filter-popover")
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(toolbar_select_trigger(
            "sb-project-filter",
            active_project_filter.as_ref().map(|_| {
                Icon::new(LucideIcon::Folder)
                    .size(palette.controls.icon_sm)
                    .text_color(palette.text_secondary)
                    .into_any_element()
            }),
            trigger_label,
            None,
            None,
            if active_project_filter.is_some() {
                palette.text_primary
            } else {
                palette.text_muted
            },
            Some(px(164.0)),
            palette,
        ))
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_all = st_proj_menu.clone();
            let st_add = st_proj_menu.clone();
            let st_manage = st_proj_menu.clone();
            let all_selected = active_pid_menu.is_none();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .id("sb-project-menu")
                        .w(px(244.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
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
                        .child({
                            let rows = proj_menu_items.iter().map(|proj| {
                                let pop_p = cx.entity();
                                let st_p = st_proj_menu.clone();
                                let pid = proj.id.clone();
                                let pid_click = proj.id.clone();
                                let is_sel = active_pid_menu.as_deref() == Some(pid.as_str());
                                let count = counts_map.get(&pid).copied().unwrap_or(0);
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
                            });
                            if proj_menu_items.len() > 8 {
                                v_flex()
                                    .id("sb-proj-opt-scroll")
                                    .max_h(px(280.0))
                                    .overflow_y_scrollbar()
                                    .gap(px(2.0))
                                    .children(rows)
                                    .into_any_element()
                            } else {
                                v_flex().gap(px(2.0)).children(rows).into_any_element()
                            }
                        })
                        .child(bubble_divider(&pal_pop))
                        .child({
                            let pop_add = cx.entity();
                            h_flex()
                                .id("sb-proj-opt-add")
                                .cursor_pointer()
                                .min_h(pal_pop.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .hover(|s| s.bg(pal_pop.action_hover()))
                                .active(|s| s.bg(pal_pop.bg_row_active))
                                .on_click(move |_, window, cx| {
                                    pop_add.update(cx, |p, cx| p.dismiss(window, cx));
                                    st_add.update(cx, |s, cx| {
                                        s.store.open_quick_search();
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::FolderPlus)
                                        .size(pal_pop.icon(13.5))
                                        .text_color(pal_pop.text_secondary),
                                )
                                .child(
                                    inline_label(
                                        t(locale, UiText::SidebarAddProject),
                                        pal_pop.fonts.xs,
                                        &pal_pop,
                                    )
                                    .text_color(pal_pop.text_primary),
                                )
                                .test_support()
                        })
                        .child({
                            let pop_m = cx.entity();
                            h_flex()
                                .id("sb-proj-opt-manage")
                                .cursor_pointer()
                                .min_h(pal_pop.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .hover(|s| s.bg(pal_pop.action_hover()))
                                .active(|s| s.bg(pal_pop.bg_row_active))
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
                                    inline_label(
                                        t(locale, UiText::SidebarManageProjects),
                                        pal_pop.fonts.xs,
                                        &pal_pop,
                                    )
                                    .text_color(pal_pop.text_primary),
                                )
                                .test_support()
                        })
                        .test_support(),
                    &pal_pop,
                ),
                "anim-sb-project-menu",
            )
        });

    let st_org = app_state.clone();
    let pal_org = *palette;
    let organize_popover = FloatingPopover::new("sb-organize-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .trigger(
            icon_button(
                "sb-organize-btn",
                LucideIcon::SlidersHorizontal,
                ControlSize::Compact,
                palette,
            )
            .tooltip(tr(locale, "Organize & sort", "整理与排序")),
        )
        .content(move |_, _, cx| {
            let pop_by_proj = cx.entity();
            let pop_chrono = cx.entity();
            let pop_updated = cx.entity();
            let pop_created = cx.entity();
            let st_by_proj = st_org.clone();
            let st_chrono = st_org.clone();
            let st_updated = st_org.clone();
            let st_created = st_org.clone();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .id("sb-organize-menu")
                        .w(px(214.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(crate::ui::controls::bubble_section_heading(
                            tr(locale, "Organize sidebar", "整理侧边栏"),
                            &pal_org,
                        ))
                        .child(select_menu_row(
                            "sb-org-by-project",
                            Some(
                                Icon::new(LucideIcon::FolderOpen)
                                    .size(pal_org.controls.icon_sm)
                                    .text_color(pal_org.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(locale, "By project", "按项目分组"),
                            None,
                            organize_mode == SidebarOrganizeMode::ByProject,
                            None,
                            &pal_org,
                            move |window, cx| {
                                st_by_proj.update(cx, |s, cx| {
                                    s.store
                                        .set_sidebar_organize_mode(SidebarOrganizeMode::ByProject);
                                    cx.notify();
                                });
                                pop_by_proj.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(select_menu_row(
                            "sb-org-chronological",
                            Some(
                                Icon::new(LucideIcon::Clock)
                                    .size(pal_org.controls.icon_sm)
                                    .text_color(pal_org.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(locale, "Chronological list", "时间线列表"),
                            None,
                            organize_mode == SidebarOrganizeMode::ChronologicalList,
                            None,
                            &pal_org,
                            move |window, cx| {
                                st_chrono.update(cx, |s, cx| {
                                    s.store.set_sidebar_organize_mode(
                                        SidebarOrganizeMode::ChronologicalList,
                                    );
                                    cx.notify();
                                });
                                pop_chrono.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(bubble_divider(&pal_org))
                        .child(crate::ui::controls::bubble_section_heading(
                            tr(locale, "Sort chats by", "对话排序方式"),
                            &pal_org,
                        ))
                        .child(select_menu_row(
                            "sb-sort-updated",
                            None,
                            tr(locale, "Recently updated", "最近活跃"),
                            None,
                            sort_order == SidebarSortOrder::RecentlyUpdated,
                            None,
                            &pal_org,
                            move |window, cx| {
                                st_updated.update(cx, |s, cx| {
                                    s.store
                                        .set_sidebar_sort_order(SidebarSortOrder::RecentlyUpdated);
                                    cx.notify();
                                });
                                pop_updated.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(select_menu_row(
                            "sb-sort-created",
                            None,
                            tr(locale, "Created", "创建时间"),
                            None,
                            sort_order == SidebarSortOrder::Created,
                            None,
                            &pal_org,
                            move |window, cx| {
                                st_created.update(cx, |s, cx| {
                                    s.store.set_sidebar_sort_order(SidebarSortOrder::Created);
                                    cx.notify();
                                });
                                pop_created.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .test_support(),
                    &pal_org,
                ),
                "anim-sb-organize-menu",
            )
        });

    let st_add_pop = app_state.clone();
    let pal_add = *palette;
    let add_project_popover = FloatingPopover::new("sb-add-project-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .trigger(
            icon_button(
                "sb-add-project-btn",
                LucideIcon::Plus,
                ControlSize::Compact,
                palette,
            )
            .tooltip(tr(
                locale,
                "New general chat or add project",
                "新建普通会话或添加项目",
            )),
        )
        .content(move |_, _, cx| {
            let pop_standalone = cx.entity();
            let pop_folder = cx.entity();
            let pop_ssh = cx.entity();
            let pop_new = cx.entity();
            let pop_clone = cx.entity();
            let st_standalone = st_add_pop.clone();
            let st_folder = st_add_pop.clone();
            let st_ssh = st_add_pop.clone();
            let st_new = st_add_pop.clone();
            let st_clone = st_add_pop.clone();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .id("sb-add-project-menu")
                        .w(px(212.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(add_project_menu_row(
                            "sb-add-standalone-chat",
                            LucideIcon::MessageSquare,
                            tr(locale, "New general chat", "新建普通会话"),
                            Some(tr(
                                locale,
                                "No fixed project — allocates a clean per-session directory (~/.qioqio/workspaces/)",
                                "不挂载固定项目，自动分配独立干净会话目录 (~/.qioqio/workspaces/)",
                            )),
                            &pal_add,
                            move |window, cx| {
                                pop_standalone.update(cx, |p, cx| p.dismiss(window, cx));
                                st_standalone.update(cx, |s, cx| {
                                    s.store.create_standalone_thread();
                                    s.probe_acp_models_for_backend(
                                        s.store.active_agent_backend,
                                        false,
                                        cx,
                                    );
                                    cx.notify();
                                });
                            },
                        ))
                        .child(bubble_divider(&pal_add))
                        .child(add_project_menu_row(
                            "sb-add-proj-new",
                            LucideIcon::FolderPlus,
                            tr(locale, "New project", "创建项目"),
                            None,
                            &pal_add,
                            move |window, cx| {
                                pop_new.update(cx, |p, cx| p.dismiss(window, cx));
                                st_new.update(cx, |s, cx| {
                                    s.store.new_project_modal =
                                        crate::state::NewProjectModalState {
                                            open: true,
                                            source_location:
                                                crate::domain::ExecutionLocationKind::Local,
                                            source_folder: None,
                                            remote_host: None,
                                            error: None,
                                        };
                                    cx.notify();
                                });
                            },
                        ))
                        .child(add_project_menu_row(
                            "sb-add-proj-folder",
                            LucideIcon::FolderOpen,
                            tr(locale, "Open local folder", "打开本地文件夹"),
                            None,
                            &pal_add,
                            move |window, cx| {
                                pop_folder.update(cx, |p, cx| p.dismiss(window, cx));
                                prompt_open_local_folder(&st_folder, locale, cx);
                            },
                        ))
                        .child(add_project_menu_row(
                            "sb-add-proj-ssh",
                            LucideIcon::Terminal,
                            tr(locale, "Open remote SSH…", "SSH 打开远程文件夹…"),
                            None,
                            &pal_add,
                            move |window, cx| {
                                pop_ssh.update(cx, |p, cx| p.dismiss(window, cx));
                                st_ssh.update(cx, |s, cx| {
                                    s.open_remote_ssh_modal(cx);
                                });
                            },
                        ))
                        .child(add_project_menu_row(
                            "sb-add-proj-clone",
                            LucideIcon::Link,
                            tr(locale, "Clone Git repo", "克隆 Git 仓库"),
                            None,
                            &pal_add,
                            move |window, cx| {
                                pop_clone.update(cx, |p, cx| p.dismiss(window, cx));
                                st_clone.update(cx, |s, cx| {
                                    s.store.open_quick_search();
                                    s.store.command_palette_query =
                                        tr(locale, "Clone Git", "克隆 Git").to_owned();
                                    cx.notify();
                                });
                            },
                        ))
                        .test_support(),
                    &pal_add,
                ),
                "anim-sb-add-project-menu",
            )
        });

    h_flex()
        .px_0()
        .pt_1()
        .pb_0p5()
        .items_center()
        .justify_between()
        .child(proj_popover)
        .child(
            h_flex()
                .items_center()
                .gap_0p5()
                .child(organize_popover)
                .child(add_project_popover),
        )
}

fn add_project_menu_row(
    id: &'static str,
    icon: LucideIcon,
    label: &str,
    tooltip_text: Option<&str>,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let pal = *palette;
    let tip = tooltip_text.map(str::to_owned);
    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_h(pal.controls.compact_h)
        .px(px(9.0))
        .py(px(4.5))
        .gap(px(9.0))
        .items_center()
        .map(crate::ui::controls::style_menu_row)
        .hover(move |s| s.bg(pal.action_hover()))
        .active(move |s| s.bg(pal.bg_row_active))
        .when_some(tip, |el, tip_text| {
            el.tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        })
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            Icon::new(icon)
                .size(pal.icon(13.5))
                .text_color(pal.text_secondary),
        )
        .child(
            inline_label(label.to_owned(), pal.fonts.xs, &pal)
                .text_color(pal.text_primary),
        )
        .test_support()
        .into_any_element()
}

/// Renders the main sidebar thread section:
/// - In All Projects + `ByProject` mode (default): collapsible project folders with indented
///   single-line threads and per-project `Show more` / `Show less` pagination (5 visible by default).
/// - In All Projects + `ChronologicalList` mode: flat sorted list with project subtitle.
/// - In single-project filter mode: flat sorted list for that project without redundant nesting.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_project_grouped_threads(
    app_state: &Entity<AppState>,
    rows: &SidebarRows,
    projects: &[Project],
    recent_threads: &[Thread],
    active_project_filter: &Option<ProjectId>,
    organize_mode: SidebarOrganizeMode,
    sort_order: SidebarSortOrder,
    expanded_project_lists: &HashSet<ProjectId>,
    active_thread_id: Option<&str>,
    search_query: &str,
    timeline_scroll_y: f32,
    density: UiDensity,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;

    let mut sorted_recent: Vec<&Thread> = recent_threads.iter().collect();
    sorted_recent.sort_by_key(|t| std::cmp::Reverse(thread_sort_timestamp(t, sort_order)));

    let use_project_groups =
        active_project_filter.is_none() && organize_mode == SidebarOrganizeMode::ByProject;

    if !use_project_groups {
        let show_subtitle = active_project_filter.is_none();
        return v_flex()
            .id("sb-group-recent")
            .gap(px(1.5))
            .when(sorted_recent.is_empty(), |g| {
                g.child(
                    div()
                        .px_2p5()
                        .py_2()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(t(locale, UiText::SidebarNoThreads)),
                )
            })
            .children(sorted_recent.into_iter().map(|thread| {
                render_orca_thread_row(
                    app_state,
                    store.active_context_menu.is_none(),
                    cx.reduce_motion(),
                    rows,
                    thread,
                    store.thread_agent_backend(&thread.id),
                    find_project(projects, &thread.project_id),
                    active_thread_id == Some(thread.id.as_str()),
                    show_subtitle,
                    false,
                    "recent",
                    timeline_scroll_y,
                    density,
                    locale,
                    palette,
                    cx,
                )
            }))
            .test_support()
            .into_any_element();
    }

    // Group non-pinned project threads by project_id (standalone chats live in "Recent" above Projects)
    let mut threads_by_proj: HashMap<&str, Vec<&Thread>> = HashMap::new();
    for th in sorted_recent {
        if find_project(projects, &th.project_id).is_some() {
            threads_by_proj
                .entry(th.project_id.as_str())
                .or_default()
                .push(th);
        }
    }

    // Sort projects by their freshest matching thread timestamp (non-empty ahead of empty)
    let mut ordered_projects: Vec<(usize, &Project)> = projects
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            search_query.is_empty()
                || threads_by_proj.contains_key(p.id.as_str())
                || p.name.to_ascii_lowercase().contains(search_query)
        })
        .collect();
    ordered_projects.sort_by(|(idx_a, a), (idx_b, b)| {
        let top_a = threads_by_proj
            .get(a.id.as_str())
            .and_then(|list| list.first())
            .map(|t| thread_sort_timestamp(t, sort_order));
        let top_b = threads_by_proj
            .get(b.id.as_str())
            .and_then(|list| list.first())
            .map(|t| thread_sort_timestamp(t, sort_order));
        match (top_a, top_b) {
            (Some(ta), Some(tb)) => tb.cmp(&ta).then_with(|| idx_a.cmp(idx_b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => idx_a.cmp(idx_b),
        }
    });

    v_flex()
        .id("sb-group-recent")
        .gap(px(6.0))
        .children(ordered_projects.into_iter().map(|(_, proj)| {
            let proj_threads = threads_by_proj
                .remove(proj.id.as_str())
                .unwrap_or_default();
            let total_in_proj = proj_threads.len();
            let is_expanded_list =
                expanded_project_lists.contains(&proj.id) || !search_query.is_empty();

            let visible_threads: Vec<&Thread> = if is_expanded_list
                || total_in_proj <= DEFAULT_VISIBLE_THREADS_PER_PROJECT
            {
                proj_threads
            } else {
                let mut slice: Vec<&Thread> = proj_threads
                    .iter()
                    .take(DEFAULT_VISIBLE_THREADS_PER_PROJECT)
                    .copied()
                    .collect();
                // Never hide the currently active thread when paginated
                if let Some(active_id) = active_thread_id
                    && !slice.iter().any(|t| t.id == active_id)
                    && let Some(active_th) = proj_threads.iter().find(|t| t.id == active_id)
                {
                    slice.push(*active_th);
                }
                slice
            };
            let hidden_count = total_in_proj.saturating_sub(visible_threads.len());
            let show_more_toggle =
                total_in_proj > DEFAULT_VISIBLE_THREADS_PER_PROJECT && search_query.is_empty();

            let pid_toggle = proj.id.clone();
            let pid_new = proj.id.clone();
            let pid_more = proj.id.clone();
            let pid_ctx_new = proj.id.clone();
            let pid_ctx_filter = proj.id.clone();
            let pid_ctx_delete = proj.id.clone();
            let name_ctx_delete = proj.name.clone();
            let path_ctx_copy = proj.root_path.clone();
            let proj_mod_overrides = proj.module_overrides.len();
            let st_toggle = app_state.clone();
            let st_new = app_state.clone();
            let st_more = app_state.clone();
            let st_ctx = app_state.clone();
            let hdr_group: SharedString = format!("sb-proj-hdr-grp-{}", proj.id).into();

            v_flex()
                .id(ElementId::Name(format!("sb-proj-grp-{}", proj.id).into()))
                .gap(px(1.5))
                // Project Folder Header Row
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("sb-proj-hdr-{}", proj.id).into()))
                        .group(hdr_group.clone())
                        .cursor_pointer()
                        .w_full()
                        .min_w_0()
                        .h(palette.controls.default_h)
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(palette.controls.radius_md)
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            let pid = pid_toggle.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_project_collapsed(&pid);
                                cx.notify();
                            });
                        })
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            let st_n = st_ctx.clone();
                            let st_f = st_ctx.clone();
                            let st_m = st_ctx.clone();
                            let st_del = st_ctx.clone();
                            let p_new = pid_ctx_new.clone();
                            let p_flt = pid_ctx_filter.clone();
                            let p_del = pid_ctx_delete.clone();
                            let p_del_name = name_ctx_delete.clone();
                            let p_path = path_ctx_copy.clone();
                            let p_mods = p_new.clone();
                            let st_mods = st_ctx.clone();
                            let proj_mods_label = match (locale, proj_mod_overrides) {
                                (Locale::ZhCn, 0) => "项目模块配置…".to_owned(),
                                (Locale::ZhCn, n) => format!("项目模块配置 ({n})…"),
                                (Locale::EnUs, 0) => "Project modules…".to_owned(),
                                (Locale::EnUs, n) => format!("Project modules ({n})…"),
                            };
                            let menu = ContextMenuBuilder::new(format!("proj-hdr-{p_new}"))
                                .item(
                                    "proj-new-thread",
                                    tr(locale, "New thread", "新建对话"),
                                    Some(LucideIcon::SquarePen),
                                    move |_, cx| {
                                        let pid = p_new.clone();
                                        st_n.update(cx, |s, cx| {
                                            s.store.primary_mode = PrimaryMode::Workspace;
                                            s.store.create_thread(Some(pid), None);
                                            cx.notify();
                                        });
                                    },
                                )
                                .item(
                                    "proj-modules",
                                    proj_mods_label,
                                    Some(LucideIcon::Blocks),
                                    move |_, cx| {
                                        let pid = p_mods.clone();
                                        st_mods.update(cx, |s, cx| {
                                            s.store.open_modules_popup_for_project(pid);
                                            cx.notify();
                                        });
                                    },
                                )
                                .item(
                                    "proj-focus",
                                    tr(locale, "Filter to project", "仅查看此项目"),
                                    Some(LucideIcon::Folder),
                                    move |_, cx| {
                                        let pid = p_flt.clone();
                                        st_f.update(cx, |s, cx| {
                                            s.store.sidebar_project_filter = Some(pid);
                                            cx.notify();
                                        });
                                    },
                                )
                                .item(
                                    "proj-copy-path",
                                    tr(locale, "Copy path", "复制路径"),
                                    Some(LucideIcon::Copy),
                                    move |_, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            p_path.clone(),
                                        ));
                                    },
                                )
                                .separator()
                                .item(
                                    "proj-manage",
                                    tr(locale, "Manage projects", "管理项目"),
                                    Some(LucideIcon::Settings2),
                                    move |_, cx| {
                                        st_m.update(cx, |s, cx| {
                                            s.store.settings_tab = SettingsTab::GitWorktrees;
                                            s.store.navigate_to_mode(
                                                PrimaryMode::Settings,
                                                timeline_scroll_y,
                                                false,
                                            );
                                            cx.notify();
                                        });
                                    },
                                )
                                .when(p_del != crate::domain::NO_PROJECT_ID, |menu| {
                                    menu.danger_item(
                                        "proj-delete",
                                        tr(locale, "Delete project", "删除项目"),
                                        Some(LucideIcon::Trash),
                                        move |_, cx| {
                                            let pid = p_del.clone();
                                            let pname = p_del_name.clone();
                                            st_del.update(cx, |s, cx| {
                                                let thread_count = s
                                                    .store
                                                    .threads
                                                    .iter()
                                                    .filter(|t| t.project_id == pid)
                                                    .count();
                                                s.store.delete_confirm_modal = Some(
                                                    crate::state::DeleteConfirmTarget::Project {
                                                        id: pid,
                                                        name: pname,
                                                        thread_count,
                                                    },
                                                );
                                                cx.notify();
                                            });
                                        },
                                    )
                                });
                            open_context_menu(&st_ctx, ev.position, menu, window, cx);
                        })
                        .child(project_folder_icon(!proj.collapsed, palette))
                        .when(proj.is_remote(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(4.0))
                                    .bg(palette.bg_surface)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.accent)
                                    .child("SSH"),
                            )
                        })
                        .child(
                            inline_label(proj.name.clone(), palette.fonts.sm, palette)
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_secondary),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .opacity(0.0)
                                .group_hover(hdr_group, |s| s.opacity(1.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(
                                    row_icon_button(
                                        ElementId::Name(format!("sb-proj-new-{}", proj.id).into()),
                                        LucideIcon::Plus,
                                        ControlSize::Compact,
                                        palette,
                                        cx,
                                    )
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .tooltip(tr(
                                        locale,
                                        "New thread in project",
                                        "在此项目中新建对话",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        let pid = pid_new.clone();
                                        st_new.update(cx, |s, cx| {
                                            s.store.primary_mode = PrimaryMode::Workspace;
                                            s.store.create_thread(Some(pid), None);
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                        .test_support(),
                )
                // Indented Threads Under Expanded Project
                .when(!proj.collapsed, |grp| {
                    grp.children(visible_threads.into_iter().map(|thread| {
                        render_orca_thread_row(
                            app_state,
                            store.active_context_menu.is_none(),
                            cx.reduce_motion(),
                            rows,
                            thread,
                            store.thread_agent_backend(&thread.id),
                            Some(proj),
                            active_thread_id == Some(thread.id.as_str()),
                            false,
                            true,
                            "recent",
                            timeline_scroll_y,
                            density,
                            locale,
                            palette,
                            cx,
                        )
                    }))
                    .when(show_more_toggle, |g| {
                        g.child(
                            h_flex()
                                .id(ElementId::Name(format!("sb-proj-more-{}", proj.id).into()))
                                .cursor_pointer()
                                .w_full()
                                .h(palette.controls.compact_h)
                                .pl(px(28.0))
                                .pr(px(8.0))
                                .items_center()
                                .rounded(palette.controls.radius_md)
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    let pid = pid_more.clone();
                                    st_more.update(cx, |s, cx| {
                                        s.store.toggle_project_list_expanded(&pid);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(if is_expanded_list {
                                            tr(locale, "Show less", "收起").to_owned()
                                        } else if hidden_count > 0 {
                                            match locale {
                                                Locale::EnUs => {
                                                    format!("Show more ({hidden_count})")
                                                }
                                                Locale::ZhCn => {
                                                    format!("展开显示 ({hidden_count})")
                                                }
                                            }
                                        } else {
                                            tr(locale, "Show more", "展开显示").to_owned()
                                        }),
                                )
                                .test_support(),
                        )
                    })
                })
                .test_support()
                .with_animation(
                    ElementId::Name(format!("project-reveal-{}-{}-{}", proj.id, proj.collapsed, is_expanded_list).into()),
                    motion::navigation_fade(cx.reduce_motion()),
                    |group, delta| group.opacity(motion::incoming_opacity(delta)),
                )
        }))
        .test_support()
        .into_any_element()
}
