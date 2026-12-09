//! Antigravity × Codex integrated Composer Top Context Shelf & unified Branch / Worktree Switcher.
//!
//! Renders a compact recessed top tray nestled seamlessly above `cmp-card` containing:
//! - Environment selector (`This Computer` / `Worktree` / Remote Daemon)
//! - Project selector (instant project switching + Open Folder / Clone Repo)
//! - Branch selector: live Git branches and linked-worktree attachment.
//! - Isolated Worktree creation under the separate workspace location control.
//! - Quick `···` entry to the full `GitModal` (Commit / Push / Smart PR)

use std::path::PathBuf;

use super::*;
use crate::infra::git::{
    GitWorktreeInfo, paths_refer_to_same_dir, shorten_display_path, validate_git_branch_name,
};

/// Renders the attached Top Context Shelf inside the unified Composer outer tray.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_workspace_top_shelf(
    app_state: &Entity<AppState>,
    branch_search_input: &Entity<InputState>,
    new_branch_input: &Entity<InputState>,
    is_worktree: bool,
    branch_label: &str,
    locale: Locale,
    viewport_w: f32,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_project = store.active_project();
    let active_directory = store.active_workdir();
    // Git data in the store is refreshed asynchronously. Check the resolved directory's
    // checkout marker before presenting branch controls from a different project.
    let has_git = active_directory.as_deref().is_some_and(|dir| {
        dir.ancestors().any(|ancestor| ancestor.join(".git").exists())
    });
    let local_directory = active_project
        .and_then(|project| crate::infra::git::resolve_existing_dir(&project.root_path));
    let is_worktree = is_worktree
        && active_directory.as_deref().is_some_and(|directory| {
            local_directory.as_deref().is_none_or(|local| directory != local)
        });
    let branch_label = if is_worktree {
        branch_label
    } else {
        active_project.map_or("", |project| project.default_branch.as_str())
    };
    let has_git = has_git && !branch_label.trim().is_empty();
    let project_name = active_project
        .map(|p| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| tr(locale, "No project", "未选择项目").to_string());
    let env_open = store.env_switcher_open;
    let proj_open = store.project_switcher_open;
    let branch_open = store.branch_switcher_open;
    let op_busy = store.worktree_op_in_flight;

    let env_popover = build_env_popover(
        app_state,
        active_directory,
        is_worktree,
        has_git,
        env_open,
        locale,
        *palette,
    );
    let project_popover = build_project_popover(
        app_state,
        &project_name,
        proj_open,
        locale,
        viewport_w,
        *palette,
    );
    let branch_popover = build_branch_switcher_popover(
        app_state,
        branch_search_input,
        new_branch_input,
        &project_name,
        is_worktree,
        branch_label,
        branch_open,
        op_busy,
        locale,
        viewport_w,
        *palette,
    );

    let st_git = app_state.clone();
    let git_actions_btn = has_git.then(|| icon_button(
        "cmp-git-actions-btn",
        LucideIcon::Ellipsis,
        ControlSize::Compact,
        palette,
    )
    .tooltip(tr(
        locale,
        "Git Commit, Push & Pull Request",
        "打开 Git 提交、推送与 PR 面板",
    ))
    .on_click(move |_, _, cx| {
        st_git.update(cx, |s, cx| {
            s.store.branch_switcher_open = false;
            s.store.project_switcher_open = false;
            s.store.env_switcher_open = false;
            s.store.git_modal_open = true;
            s.refresh_live_git_diff(cx);
            cx.notify();
        });
    }));

    let shelf_bg = if palette.is_dark {
        palette.bg_sidebar
    } else {
        palette.bg_sidebar.opacity(0.68)
    };
    let shelf_border = if palette.is_dark {
        palette.border_subtle
    } else {
        palette.border.opacity(0.55)
    };
    let shelf_sep = || {
        div()
            .w(px(1.0))
            .h(px(12.0))
            .mx(px(2.0))
            .flex_shrink_0()
            .bg(palette.border_subtle)
    };

    h_flex()
        .id("cmp-workspace-shelf")
        .mx_3p5()
        .h(px(32.0))
        .px_2p5()
        .rounded_t(px(12.0))
        .bg(shelf_bg)
        .border_t_1()
        .border_x_1()
        .border_color(shelf_border)
        .items_center()
        .justify_between()
        .gap_1()
        .overflow_hidden()
        .test_support()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(2.0))
                .overflow_hidden()
                .child(env_popover)
                .child(shelf_sep())
                .child(project_popover)
                .when(has_git, |row| {
                    row.child(shelf_sep()).child(branch_popover)
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .when_some(git_actions_btn, gpui_kit::ParentElement::child),
        )
}

#[allow(clippy::too_many_arguments)]
fn build_env_popover(
    app_state: &Entity<AppState>,
    directory: Option<PathBuf>,
    is_worktree: bool,
    can_create_worktree: bool,
    open: bool,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let app = app_state.clone();
    let st_open = app_state.clone();
    let (leading, location_kind, fg) = if is_worktree {
        (
            h_flex()
                .items_center()
                .gap_1()
                .child(div().size(px(5.5)).rounded_full().bg(palette.accent))
                .child(
                    Icon::new(LucideIcon::GitFork)
                        .size(palette.icon(12.5))
                        .text_color(palette.accent),
                )
                .into_any_element(),
            "Worktree".to_string(),
            palette.accent,
        )
    } else {
        (
            Icon::new(LucideIcon::SquareTerminal)
                .size(palette.icon(13.0))
                .text_color(palette.text_muted)
                .into_any_element(),
            tr(locale, "This Computer", "本机").to_string(),
            palette.text_secondary,
        )
    };

    let mut location_hint = match &directory {
        Some(path) => format!(
            "{}：{}",
            tr(locale, "Working directory", "执行目录"),
            path.display(),
        ),
        None => tr(locale, "No working directory selected", "尚未选择执行目录").to_string(),
    };
    if can_create_worktree {
        location_hint.push('\n');
        location_hint.push_str(tr(
            locale,
            "Change execution location or create an isolated Worktree",
            "切换执行位置或新建隔离 Worktree",
        ));
    }
    // Show a useful path suffix rather than repeating the adjacent project name.
    let label = directory
        .as_deref()
        .and_then(|path| {
            let name = path.file_name()?.to_string_lossy();
            let parent = path.parent().and_then(std::path::Path::file_name);
            Some(match parent {
                Some(parent) => format!("…/{}/{name}", parent.to_string_lossy()),
                None => name.into_owned(),
            })
        })
        .unwrap_or_else(|| {
            if directory.is_some() {
                location_kind.clone()
            } else {
                tr(locale, "Location", "执行位置").to_string()
            }
        });
    let trigger_btn = toolbar_select_trigger(
        "cmp-env-trigger",
        Some(leading),
        label,
        None,
        None,
        fg,
        Some(px(132.0)),
        &palette,
    )
    .tooltip(location_hint);
    let full_location = directory.as_deref().map(shorten_display_path);

    FloatingPopover::new("cmp-env-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .open(open)
        .on_open_change(move |is_open, _, cx| {
            st_open.update(cx, |s, cx| {
                if s.store.env_switcher_open != *is_open {
                    s.store.env_switcher_open = *is_open;
                    if *is_open {
                        s.store.project_switcher_open = false;
                        s.store.branch_switcher_open = false;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, window, cx| {
            let pop = cx.entity();
            let worktree_name = window.use_keyed_state(
                "cmp-new-isolated-worktree-name",
                cx,
                |window, cx| InputState::new(window, cx)
                    .placeholder(tr(locale, "Optional branch name", "分支名（可选）")),
            );
            let name_for_create = worktree_name.clone();
            let input_app = app.clone();
            let store = &app.read(cx).store;
            let wt_root_short = shorten_display_path(&store.config.resolve_worktree_root_dir());
            let remotes = store.config.remote_daemons.clone();
            let st_local = app.clone();
            let st_wt = app.clone();
            let st_manage = app.clone();
            let pop_local = pop.clone();
            let pop_wt = pop.clone();
            let pop_manage = pop.clone();

            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-env-panel")
                        .w(px(272.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .test_support()
                        .child(section_heading(
                            tr(locale, "Execution location", "执行位置"),
                            &palette,
                        ))
                        .when_some(full_location, |col, path| {
                            col.child(
                                div()
                                    .px_2()
                                    .pb_1()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(path),
                            )
                        })
                        .when(can_create_worktree, |col| col.child(two_line_menu_row(
                            "cmp-env-local",
                            LucideIcon::SquareTerminal,
                            if !is_worktree {
                                palette.accent
                            } else {
                                palette.text_muted
                            },
                            tr(locale, "Main checkout", "主工作目录"),
                            tr(
                                locale,
                                "Work directly in main checkout",
                                "直接在仓库主工作目录开发",
                            ),
                            !is_worktree,
                            &palette,
                            move |window, cx| {
                                st_local.update(cx, |s, cx| {
                                    s.switch_to_main_checkout_live(cx);
                                });
                                pop_local.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        )))
                        .when(can_create_worktree, |col| {
                            col.child(crate::ui::controls::bubble_divider(&palette))
                                .child(section_heading(
                                    tr(locale, "Isolated Worktree", "隔离 Worktree"),
                                    &palette,
                                ))
                                .child(
                                    div()
                                        .id("cmp-wt-name")
                                        .px_2()
                                        .test_support()
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(&worktree_name).small(),
                                                &worktree_name,
                                                &input_app,
                                            ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .px_2()
                                        .pb_1()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(wt_root_short),
                                        )
                                        .child(
                                            action_button(
                                                "cmp-wt-create-new",
                                                tr(locale, "Create Worktree", "新建 Worktree"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                &palette,
                                            )
                                            .icon(Icon::new(LucideIcon::GitFork))
                                            .on_click(move |_, window, cx| {
                                                let raw = name_for_create.read(cx).value();
                                                let custom = (!raw.trim().is_empty())
                                                    .then(|| raw.trim().to_owned());
                                                name_for_create.update(cx, |input, cx| {
                                                    input.set_value("", window, cx);
                                                });
                                                st_wt.update(cx, |s, cx| {
                                                    s.create_new_worktree_live(custom, cx);
                                                });
                                                pop_wt.update(cx, |p, cx| p.dismiss(window, cx));
                                            }),
                                        ),
                                )
                        })
                        .when(!remotes.is_empty(), |col| {
                            col.child(crate::ui::controls::bubble_divider(&palette))
                                .child(section_heading(
                                    tr(locale, "Remote Daemons", "远端守护进程"),
                                    &palette,
                                ))
                                .children(remotes.into_iter().enumerate().map(|(idx, rem)| {
                                    let st_r = app.clone();
                                    let pop_r = pop.clone();
                                    let url = rem.ws_url.clone();
                                    two_line_menu_row(
                                        ElementId::Name(format!("cmp-env-remote-{idx}").into()),
                                        LucideIcon::Globe,
                                        palette.text_muted,
                                        rem.name,
                                        url,
                                        false,
                                        &palette,
                                        move |window, cx| {
                                            st_r.update(cx, |s, cx| {
                                                s.store.env_switcher_open = false;
                                                s.store.integrations_tab =
                                                    IntegrationsTab::Endpoints;
                                                s.store.navigate_to_mode(
                                                    PrimaryMode::Integrations,
                                                    0.0,
                                                    false,
                                                );
                                                cx.notify();
                                            });
                                            pop_r.update(cx, |p, cx| p.dismiss(window, cx));
                                        },
                                    )
                                }))
                        })
                        .child(crate::ui::controls::bubble_divider(&palette))
                        .child(
                            h_flex()
                                .id("cmp-env-manage-remotes")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .items_center()
                                .gap_2()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    st_manage.update(cx, |s, cx| {
                                        s.store.env_switcher_open = false;
                                        s.store.integrations_tab = IntegrationsTab::Endpoints;
                                        s.store.navigate_to_mode(
                                            PrimaryMode::Integrations,
                                            0.0,
                                            false,
                                        );
                                        cx.notify();
                                    });
                                    pop_manage.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::Globe)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(tr(
                                            locale,
                                            "Manage remote endpoints…",
                                            "管理远端端点…",
                                        )),
                                )
                                .test_support(),
                        ),
                    &palette,
                ),
                "anim-pop-env-switcher",
                Placement::Top,
            )
        })
}

fn build_project_popover(
    app_state: &Entity<AppState>,
    project_name: &str,
    open: bool,
    locale: Locale,
    viewport_w: f32,
    palette: DesktopPalette,
) -> FloatingPopover {
    let app = app_state.clone();
    let st_open = app_state.clone();
    let max_trigger_w = if viewport_w < 1120.0 {
        px(136.0)
    } else {
        px(184.0)
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-project-trigger",
        Some(
            Icon::new(LucideIcon::Folder)
                .size(palette.icon(13.0))
                .text_color(palette.text_secondary)
                .into_any_element(),
        ),
        project_name.to_string(),
        None,
        None,
        palette.text_secondary,
        Some(max_trigger_w),
        &palette,
    );

    FloatingPopover::new("cmp-project-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .open(open)
        .on_open_change(move |is_open, _, cx| {
            st_open.update(cx, |s, cx| {
                if s.store.project_switcher_open != *is_open {
                    s.store.project_switcher_open = *is_open;
                    if *is_open {
                        s.store.env_switcher_open = false;
                        s.store.branch_switcher_open = false;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store = &app.read(cx).store;
            let active_proj_id = store.active_project().map(|p| p.id.clone());
            let projects: Vec<(String, String, String)> = store
                .projects
                .iter()
                .map(|p| {
                    let short = shorten_display_path(std::path::Path::new(&p.root_path));
                    (p.id.clone(), p.name.clone(), short)
                })
                .collect();
            let st_open_dir = app.clone();
            let st_clone = app.clone();
            let pop_dir = pop.clone();
            let pop_clone = pop.clone();

            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-project-panel")
                        .w(px(286.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .test_support()
                        .child(section_heading(tr(locale, "Projects", "项目"), &palette))
                        .child(
                            v_flex()
                                .id("cmp-project-list")
                                .max_h(px(220.0))
                                .overflow_y_scrollbar()
                                .gap(px(1.0))
                                .children(projects.into_iter().enumerate().map(
                                    |(idx, (pid, name, short_path))| {
                                        let is_active =
                                            active_proj_id.as_deref() == Some(pid.as_str());
                                        let st_pick = app.clone();
                                        let pop_pick = pop.clone();
                                        two_line_menu_row(
                                            ElementId::Name(format!("cmp-proj-item-{idx}").into()),
                                            LucideIcon::Folder,
                                            if is_active {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            },
                                            name,
                                            short_path,
                                            is_active,
                                            &palette,
                                            move |window, cx| {
                                                let id = pid.clone();
                                                st_pick.update(cx, |s, cx| {
                                                    s.store.switch_active_thread_project(&id);
                                                    s.refresh_live_git_diff(cx);
                                                    cx.notify();
                                                });
                                                pop_pick.update(cx, |p, cx| p.dismiss(window, cx));
                                            },
                                        )
                                    },
                                )),
                        )
                        .child(crate::ui::controls::bubble_divider(&palette))
                        .child(
                            h_flex()
                                .id("cmp-proj-open-folder")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .items_center()
                                .gap_2()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    st_open_dir.update(cx, |s, cx| {
                                        s.store.project_switcher_open = false;
                                        cx.notify();
                                    });
                                    pop_dir.update(cx, |p, cx| p.dismiss(window, cx));
                                    crate::ui::command_palette::prompt_open_local_folder(
                                        &st_open_dir,
                                        locale,
                                        cx,
                                    );
                                })
                                .child(
                                    Icon::new(LucideIcon::FolderPlus)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Open local folder…",
                                            "打开本地文件夹…",
                                        )),
                                )
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id("cmp-proj-clone-repo")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .items_center()
                                .gap_2()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    st_clone.update(cx, |s, cx| {
                                        s.store.project_switcher_open = false;
                                        s.store.open_quick_search();
                                        cx.notify();
                                    });
                                    pop_clone.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::Globe)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(tr(
                                            locale,
                                            "Clone Git repository…",
                                            "克隆 Git 仓库…",
                                        )),
                                )
                                .test_support(),
                        ),
                    &palette,
                ),
                "anim-pop-project-switcher",
                Placement::Top,
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn build_branch_switcher_popover(
    app_state: &Entity<AppState>,
    branch_search_input: &Entity<InputState>,
    new_branch_input: &Entity<InputState>,
    project_name: &str,
    is_worktree: bool,
    branch_label: &str,
    open: bool,
    op_busy: bool,
    locale: Locale,
    viewport_w: f32,
    palette: DesktopPalette,
) -> FloatingPopover {
    let app = app_state.clone();
    let st_open = app_state.clone();
    let search_in = branch_search_input.clone();
    let new_branch_in = new_branch_input.clone();
    let repo_label = project_name.to_string();
    let active_branch = branch_label.to_string();

    let max_trigger_w = if viewport_w < 1120.0 {
        px(150.0)
    } else {
        px(210.0)
    };
    let (trigger_icon, trigger_icon_color, trigger_fg) = if is_worktree {
        (LucideIcon::GitFork, palette.accent, palette.accent)
    } else {
        (
            LucideIcon::GitBranch,
            palette.text_muted,
            palette.text_secondary,
        )
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-branch-badge",
        Some(
            Icon::new(trigger_icon)
                .size(palette.icon(13.0))
                .text_color(trigger_icon_color)
                .into_any_element(),
        ),
        if op_busy {
            format!("{branch_label}…")
        } else {
            branch_label.to_string()
        },
        None,
        None,
        trigger_fg,
        Some(max_trigger_w),
        &palette,
    )
    .tooltip(tr(
        locale,
        "Switch Git branch",
        "切换 Git 分支",
    ));

    let pop_w = 344.0_f32.min((viewport_w - 24.0).max(280.0));

    FloatingPopover::new("cmp-branch-switcher-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .open(open)
        .on_open_change(move |is_open, _, cx| {
            st_open.update(cx, |s, cx| {
                if s.store.branch_switcher_open != *is_open {
                    s.store.branch_switcher_open = *is_open;
                    if *is_open {
                        s.store.env_switcher_open = false;
                        s.store.project_switcher_open = false;
                        s.store.branch_create_mode = false;
                        s.refresh_live_git_diff(cx);
                    } else {
                        s.store.branch_create_mode = false;
                        s.store.branch_switcher_query.clear();
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store = &app.read(cx).store;
            let input_val = search_in.read(cx).value().to_string();
            let raw_query = if !input_val.is_empty() {
                input_val
            } else {
                store.branch_switcher_query.clone()
            };
            let trimmed_query = raw_query.trim().to_string();
            let query_lower = trimmed_query.to_ascii_lowercase();
            let create_mode = store.branch_create_mode;
            let active_workdir = store.active_workdir();
            let active_wt_path_short = active_workdir
                .as_deref()
                .map(shorten_display_path)
                .unwrap_or_default();

            let mut all_branches = store.git_branches.clone();
            if all_branches.is_empty() && !active_branch.trim().is_empty() {
                all_branches.push(active_branch.clone());
            }
            let worktrees = store.git_worktrees.clone();

            let mut filtered_branches: Vec<String> = all_branches
                .iter()
                .filter(|b| {
                    query_lower.is_empty() || b.to_ascii_lowercase().contains(&query_lower)
                })
                .cloned()
                .collect();
            // Always pin the currently active branch first (Antigravity / Codex parity),
            // followed by available local branches and worktree-occupied branches.
            filtered_branches.sort_by(|a, b| {
                let a_cur = a == &active_branch;
                let b_cur = b == &active_branch;
                let a_occ = worktrees.iter().any(|wt| {
                    wt.branch.as_deref() == Some(a.as_str())
                        && active_workdir
                            .as_deref()
                            .is_none_or(|ad| !paths_refer_to_same_dir(&wt.path, ad))
                });
                let b_occ = worktrees.iter().any(|wt| {
                    wt.branch.as_deref() == Some(b.as_str())
                        && active_workdir
                            .as_deref()
                            .is_none_or(|ad| !paths_refer_to_same_dir(&wt.path, ad))
                });
                b_cur
                    .cmp(&a_cur)
                    .then_with(|| a_occ.cmp(&b_occ))
                    .then_with(|| a.cmp(b))
            });

            let linked_worktrees: Vec<GitWorktreeInfo> = worktrees
                .iter()
                .filter(|wt| !wt.is_main)
                .filter(|wt| {
                    if query_lower.is_empty() {
                        return true;
                    }
                    let br_hit = wt
                        .branch
                        .as_deref()
                        .is_some_and(|b| b.to_ascii_lowercase().contains(&query_lower));
                    let path_hit = wt
                        .path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&query_lower);
                    br_hit || path_hit
                })
                .cloned()
                .collect();

            let has_any_linked_wt = worktrees.iter().any(|wt| !wt.is_main);
            let can_quick_create = !trimmed_query.is_empty()
                && validate_git_branch_name(&trimmed_query).is_ok()
                && !all_branches.iter().any(|b| b == &trimmed_query);

            let search_clear = search_in.clone();
            let search_clear_on_quick = search_in.clone();
            let search_for_rows = search_in.clone();
            let app_search_ctx = app.clone();
            let app_new_ctx = app.clone();
            let st_clear = app.clone();
            let st_local = app.clone();
            let st_merge = app.clone();
            let st_rm_active = app.clone();
            let st_quick_create = app.clone();
            let st_open_create = app.clone();
            let st_confirm_create = app.clone();
            let st_cancel_create = app.clone();
            let st_git_modal = app.clone();
            let pop_local = pop.clone();
            let pop_merge = pop.clone();
            let pop_rm_active = pop.clone();
            let pop_quick = pop.clone();
            let pop_confirm = pop.clone();
            let pop_modal = pop.clone();
            let new_branch_for_confirm = new_branch_in.clone();
            let quick_branch_name = trimmed_query.clone();
            let branch_list_max_h = if is_worktree && has_any_linked_wt {
                px(58.0)
            } else if has_any_linked_wt {
                px(86.0)
            } else if is_worktree {
                px(114.0)
            } else {
                px(168.0)
            };
            let prev_wt_max_h = px(88.0);

            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-branch-switcher-panel")
                        .w(px(pop_w))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .test_support()
                        // 1. Live search bar (Codex-style)
                        .child(
                            h_flex()
                                .id("cmp-branch-search-bar")
                                .h(px(30.0))
                                .px_2()
                                .gap_1p5()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border_subtle)
                                .test_support()
                                .child(
                                    Icon::new(LucideIcon::Search)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .id("cmp-branch-search-input")
                                        .flex_1()
                                        .min_w_0()
                                        .test_support()
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(&search_in)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .small(),
                                                &search_in,
                                                &app_search_ctx,
                                            ),
                                        ),
                                )
                                .when(!raw_query.is_empty(), |bar| {
                                    bar.child(
                                        h_flex()
                                            .id("cmp-branch-search-clear")
                                            .cursor_pointer()
                                            .size(px(20.0))
                                            .rounded_md()
                                            .items_center()
                                            .justify_center()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, window, cx| {
                                                search_clear.update(cx, |i, cx| {
                                                    i.set_value("", window, cx);
                                                });
                                                st_clear.update(cx, |s, cx| {
                                                    s.store.branch_switcher_query.clear();
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::X)
                                                    .size(palette.icon(12.0))
                                                    .text_color(palette.text_muted),
                                            )
                                            .test_support(),
                                    )
                                }),
                        )
                        // 2. Active Worktree quiet inline action bar (only when in Worktree mode;
                        // avoids duplicating the branch name already highlighted at row 1 below)
                        .when(is_worktree, |col| {
                            col.child(
                                v_flex()
                                    .id("cmp-wt-active-bar")
                                    .px_2()
                                    .py_1p5()
                                    .gap_1p5()
                                    .border_b_1()
                                    .border_color(palette.border_subtle)
                                    .test_support()
                                    .when(!active_wt_path_short.is_empty(), |box_el| {
                                        box_el.child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(LucideIcon::GitFork)
                                                        .size(palette.icon(11.5))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(active_wt_path_short.clone()),
                                                ),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(mini_pill_action(
                                                "cmp-wt-switch-local",
                                                tr(locale, "Main checkout", "切回主目录"),
                                                palette.text_primary,
                                                palette.bg_canvas,
                                                &palette,
                                                move |window, cx| {
                                                    st_local.update(cx, |s, cx| {
                                                        s.switch_to_main_checkout_live(cx);
                                                    });
                                                    pop_local
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                },
                                            ))
                                            .child(mini_pill_action(
                                                "cmp-wt-merge",
                                                tr(locale, "Merge", "合并"),
                                                palette.accent,
                                                palette.bg_canvas,
                                                &palette,
                                                move |window, cx| {
                                                    st_merge.update(cx, |s, cx| {
                                                        s.merge_active_worktree_live(cx);
                                                    });
                                                    pop_merge
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                },
                                            ))
                                            .child(mini_pill_action(
                                                "cmp-wt-remove-active",
                                                tr(locale, "Remove", "移除"),
                                                palette.danger,
                                                palette.bg_canvas,
                                                &palette,
                                                move |window, cx| {
                                                    st_rm_active.update(cx, |s, cx| {
                                                        s.remove_active_worktree_live(cx);
                                                    });
                                                    pop_rm_active
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                },
                                            )),
                                    ),
                            )
                        })
                        // 3. Repository header + local branches list (Antigravity-style occupied detection)
                        .child(
                            h_flex()
                                .px_2()
                                .pt_1p5()
                                .pb_0p5()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child(repo_label.clone()),
                                ),
                        )
                        .child(
                            v_flex()
                                .id("cmp-branch-list")
                                .max_h(branch_list_max_h)
                                .overflow_hidden()
                                .overflow_y_scrollbar()
                                .gap(px(1.0))
                                .when(filtered_branches.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .px_2p5()
                                            .py_2()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "No matching branches",
                                                "未找到匹配的分支",
                                            )),
                                    )
                                })
                                .children(filtered_branches.into_iter().enumerate().map(
                                    |(idx, branch)| {
                                        let is_current = branch == active_branch;
                                        let occupied_wt = worktrees
                                            .iter()
                                            .find(|wt| {
                                                wt.branch.as_deref() == Some(branch.as_str())
                                                    && active_workdir.as_deref().is_none_or(|ad| {
                                                        !paths_refer_to_same_dir(&wt.path, ad)
                                                    })
                                            })
                                            .cloned();
                                        let st_pick = app.clone();
                                        let pop_pick = pop.clone();
                                        let br_name = branch.clone();
                                        let search_clear_row = search_for_rows.clone();

                                        if let Some(wt) = occupied_wt {
                                            let short_wt = shorten_display_path(&wt.path);
                                            let subtitle = match locale {
                                                Locale::EnUs => {
                                                    format!("Checked out in {short_wt}")
                                                }
                                                Locale::ZhCn => {
                                                    format!("已在 {short_wt} 检出")
                                                }
                                            };
                                            return h_flex()
                                                .id(ElementId::Name(
                                                    format!("cmp-branch-item-{idx}").into(),
                                                ))
                                                .flex_shrink_0()
                                                .cursor_pointer()
                                                .px_2()
                                                .py_1()
                                                .gap_2()
                                                .items_start()
                                                .rounded(px(
                                                    crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS,
                                                ))
                                                .hover(|s| s.bg(palette.bg_row_hover))
                                                .on_click(move |_, window, cx| {
                                                    let target = wt.clone();
                                                    st_pick.update(cx, |s, cx| {
                                                        s.attach_existing_worktree_live(target, cx);
                                                    });
                                                    pop_pick
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                })
                                                .child(
                                                    div().pt(px(2.0)).child(
                                                        Icon::new(LucideIcon::GitBranch)
                                                            .size(palette.icon(13.0))
                                                            .text_color(palette.text_muted),
                                                    ),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap(px(1.0))
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(palette.text_muted)
                                                                .child(branch),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(palette.fonts.micro)
                                                                .text_color(
                                                                    palette.text_muted.opacity(0.85),
                                                                )
                                                                .child(subtitle),
                                                        ),
                                                )
                                                .test_support()
                                                .into_any_element();
                                        }

                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("cmp-branch-item-{idx}").into(),
                                            ))
                                            .flex_shrink_0()
                                            .h(px(28.0))
                                            .cursor_pointer()
                                            .px_2()
                                            .gap_2()
                                            .items_center()
                                            .rounded(px(
                                                crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS,
                                            ))
                                            .bg(if is_current {
                                                palette.bg_row_active
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, window, cx| {
                                                search_clear_row.update(cx, |i, cx| {
                                                    i.set_value("", window, cx);
                                                });
                                                if !is_current {
                                                    let b = br_name.clone();
                                                    st_pick.update(cx, |s, cx| {
                                                        s.checkout_branch_live(b, cx);
                                                    });
                                                }
                                                pop_pick
                                                    .update(cx, |p, cx| p.dismiss(window, cx));
                                            })
                                            .child(
                                                Icon::new(LucideIcon::GitBranch)
                                                    .size(palette.icon(13.0))
                                                    .text_color(if is_current {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(if is_current {
                                                        gpui_kit::FontWeight::SEMIBOLD
                                                    } else {
                                                        gpui_kit::FontWeight::NORMAL
                                                    })
                                                    .text_color(palette.text_primary)
                                                    .child(branch),
                                            )
                                            .when(is_current, |r| {
                                                r.child(
                                                    Icon::new(LucideIcon::Check)
                                                        .size(palette.icon(13.0))
                                                        .text_color(palette.accent),
                                                )
                                            })
                                            .test_support()
                                            .into_any_element()
                                    },
                                )),
                        )
                        // 4. Create & checkout new branch (Codex-style)
                        .child(if create_mode {
                            h_flex()
                                .id("cmp-branch-create-bar")
                                .px_1p5()
                                .py_1()
                                .gap_1()
                                .items_center()
                                .test_support()
                                .child(
                                    div()
                                        .id("cmp-branch-create-input")
                                        .flex_1()
                                        .min_w_0()
                                        .test_support()
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(&new_branch_in).small(),
                                                &new_branch_in,
                                                &app_new_ctx,
                                            ),
                                        ),
                                )
                                .child(
                                    action_button(
                                        "cmp-branch-create-confirm",
                                        tr(locale, "Create", "创建"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .on_click(move |_, window, cx| {
                                        let name = new_branch_for_confirm
                                            .read(cx)
                                            .value()
                                            .to_string();
                                        if name.trim().is_empty() {
                                            return;
                                        }
                                        new_branch_for_confirm.update(cx, |i, cx| {
                                            i.set_value("", window, cx);
                                        });
                                        st_confirm_create.update(cx, |s, cx| {
                                            s.create_and_checkout_branch_live(name, cx);
                                        });
                                        pop_confirm.update(cx, |p, cx| p.dismiss(window, cx));
                                    }),
                                )
                                .child(
                                    icon_button(
                                        "cmp-branch-create-cancel",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_cancel_create.update(cx, |s, cx| {
                                            s.store.branch_create_mode = false;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .into_any_element()
                        } else if can_quick_create {
                            h_flex()
                                .id("cmp-branch-quick-create")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    let b = quick_branch_name.clone();
                                    search_clear_on_quick.update(cx, |i, cx| {
                                        i.set_value("", window, cx);
                                    });
                                    st_quick_create.update(cx, |s, cx| {
                                        s.create_and_checkout_branch_live(b, cx);
                                    });
                                    pop_quick.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::Plus)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent)
                                        .child(match locale {
                                            Locale::EnUs => {
                                                format!("Create & checkout \"{trimmed_query}\"")
                                            }
                                            Locale::ZhCn => {
                                                format!("创建并检出 \"{trimmed_query}\"")
                                            }
                                        }),
                                )
                                .test_support()
                                .into_any_element()
                        } else {
                            h_flex()
                                .id("cmp-branch-create-btn")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_open_create.update(cx, |s, cx| {
                                        s.store.branch_create_mode = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Plus)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Create & checkout new branch…",
                                            "创建并检出新分支…",
                                        )),
                                )
                                .test_support()
                                .into_any_element()
                        })
                        // 6. Previous Worktrees (Antigravity-style discovery & quick cleanup)
                        .when(has_any_linked_wt, |col| {
                            col.child(crate::ui::controls::bubble_divider(&palette))
                                .child(
                                    h_flex()
                                        .id("cmp-wt-previous-header")
                                        .px_2()
                                        .pt_1()
                                        .pb_0p5()
                                        .items_center()
                                        .justify_between()
                                        .test_support()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    locale,
                                                    "Previous Worktrees",
                                                    "已有工作树",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(format!("{}", linked_worktrees.len())),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .id("cmp-wt-previous-list")
                                        .max_h(prev_wt_max_h)
                                        .overflow_hidden()
                                        .overflow_y_scrollbar()
                                        .gap(px(1.0))
                                        .children(linked_worktrees.into_iter().enumerate().map(
                                            |(idx, wt)| {
                                                render_previous_worktree_row(
                                                    idx,
                                                    wt,
                                                    active_workdir.as_deref(),
                                                    &app,
                                                    &pop,
                                                    locale,
                                                    palette,
                                                )
                                            },
                                        )),
                                )
                        })
                        // 7. Footer entry to full Git Modal (Commit / Push / Smart PR)
                        .child(crate::ui::controls::bubble_divider(&palette))
                        .child(
                            h_flex()
                                .id("cmp-branch-open-git-modal")
                                .cursor_pointer()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, window, cx| {
                                    st_git_modal.update(cx, |s, cx| {
                                        s.store.branch_switcher_open = false;
                                        s.store.git_modal_open = true;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                    pop_modal.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::GitPullRequest)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(tr(
                                            locale,
                                            "Commit, Push & Pull Request…",
                                            "提交、推送与 Pull Request…",
                                        )),
                                )
                                .test_support(),
                        ),
                    &palette,
                ),
                "anim-pop-branch-switcher",
                Placement::Top,
            )
        })
}

fn render_previous_worktree_row(
    idx: usize,
    wt: GitWorktreeInfo,
    active_workdir: Option<&std::path::Path>,
    app: &Entity<AppState>,
    pop: &Entity<gpui_kit::base::PopoverState>,
    locale: Locale,
    palette: DesktopPalette,
) -> gpui_kit::AnyElement {
    let is_attached =
        active_workdir.is_some_and(|ad| paths_refer_to_same_dir(&wt.path, ad));
    let title = wt.branch.clone().unwrap_or_else(|| {
        wt.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("worktree")
            .to_string()
    });
    let short_path = shorten_display_path(&wt.path);
    let subtitle = if wt.prunable {
        match locale {
            Locale::EnUs => format!("{short_path} · missing"),
            Locale::ZhCn => format!("{short_path} · 目录已缺失"),
        }
    } else {
        short_path
    };

    let st_attach = app.clone();
    let st_rm = app.clone();
    let pop_attach = pop.clone();
    let wt_for_attach = wt.clone();
    let rm_path: PathBuf = wt.path.clone();
    let rm_branch = wt.branch.clone();

    h_flex()
        .id(ElementId::Name(format!("cmp-wt-item-{idx}").into()))
        .flex_shrink_0()
        .h(px(43.0))
        .cursor_pointer()
        .px_2()
        .py(px(2.0))
        .gap_2()
        .items_center()
        .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
        .bg(if is_attached {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .on_click(move |_, window, cx| {
            let target = wt_for_attach.clone();
            st_attach.update(cx, |s, cx| {
                s.attach_existing_worktree_live(target, cx);
            });
            pop_attach.update(cx, |p, cx| p.dismiss(window, cx));
        })
        .child(
            Icon::new(LucideIcon::GitFork)
                .size(palette.icon(13.0))
                .text_color(if is_attached {
                    palette.accent
                } else {
                    palette.text_muted
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.0))
                .child(
                    div()
                        .truncate()
                        .text_size(palette.fonts.xs)
                        .font_weight(if is_attached {
                            gpui_kit::FontWeight::SEMIBOLD
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(subtitle),
                ),
        )
        .when(is_attached, |r| {
            r.child(
                Icon::new(LucideIcon::Check)
                    .size(palette.icon(12.5))
                    .text_color(palette.accent),
            )
        })
        .child(
            h_flex()
                .id(ElementId::Name(format!("cmp-wt-rm-{idx}").into()))
                .cursor_pointer()
                .size(px(22.0))
                .flex_shrink_0()
                .rounded_md()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette.danger.opacity(0.14)))
                .tooltip(move |window, cx| {
                    Tooltip::new(tr(locale, "Remove worktree", "移除此 Worktree"))
                        .build(window, cx)
                })
                .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let p = rm_path.clone();
                    let b = rm_branch.clone();
                    st_rm.update(cx, |s, cx| {
                        s.remove_worktree_by_path_live(p, b, cx);
                    });
                })
                .child(
                    Icon::new(LucideIcon::Trash)
                        .size(palette.icon(12.0))
                        .text_color(palette.text_muted),
                )
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

fn section_heading(label: impl Into<gpui_kit::SharedString>, palette: &DesktopPalette) -> gpui_kit::AnyElement {
    div()
        .px_2()
        .pt_1()
        .pb_0p5()
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(palette.text_muted)
        .child(label.into())
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn two_line_menu_row(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    icon_color: gpui_kit::Hsla,
    title: impl Into<gpui_kit::SharedString>,
    subtitle: impl Into<gpui_kit::SharedString>,
    selected: bool,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui_kit::AnyElement {
    let pal = *palette;
    h_flex()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1p5()
        .gap_2()
        .items_start()
        .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
        .bg(if selected {
            pal.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(pal.bg_row_hover))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            div().pt(px(2.0)).child(
                Icon::new(icon)
                    .size(pal.icon(13.0))
                    .text_color(icon_color),
            ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.0))
                .child(
                    div()
                        .truncate()
                        .text_size(pal.fonts.xs)
                        .font_weight(if selected {
                            gpui_kit::FontWeight::SEMIBOLD
                        } else {
                            gpui_kit::FontWeight::MEDIUM
                        })
                        .text_color(pal.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(subtitle.into()),
                ),
        )
        .when(selected, |r| {
            r.child(
                div().pt(px(2.0)).child(
                    Icon::new(LucideIcon::Check)
                        .size(pal.icon(13.0))
                        .text_color(pal.accent),
                ),
            )
        })
        .test_support()
        .into_any_element()
}

fn mini_pill_action(
    id: impl Into<ElementId>,
    label: &'static str,
    fg: gpui_kit::Hsla,
    bg: gpui_kit::Hsla,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui_kit::AnyElement {
    let border = palette.border_subtle;
    let hover_bg = palette.bg_row_hover;
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py(px(3.0))
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(border)
        .hover(move |s| s.bg(hover_bg))
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(fg)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
        .test_support()
        .into_any_element()
}
