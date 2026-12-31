//! Antigravity × Codex integrated Composer Top Context Shelf & unified Branch / Worktree Switcher.
//!
//! Workspace selectors share the conversation column with the composer below.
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
    project_search_input: &Entity<InputState>,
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
    let is_no_project = active_project.is_none();
    let exec_loc = if active_project.is_some_and(crate::domain::Project::is_remote) {
        crate::domain::ExecutionLocationKind::RemoteSsh
    } else {
        store.draft_execution_location
    };
    let remote_host = active_project
        .and_then(|p| p.remote_host_id.clone())
        .or_else(|| store.draft_remote_host.clone());
    let active_directory = store.active_workdir();
    // Git data in the store is refreshed asynchronously. Check the resolved directory's
    // checkout marker before presenting branch controls from a different project.
    let has_git = active_project.is_some()
        && exec_loc == crate::domain::ExecutionLocationKind::Local
        && active_directory
            .as_deref()
            .is_some_and(|dir| dir.ancestors().any(|ancestor| ancestor.join(".git").exists()));
    let local_directory = active_project
        .filter(|p| !p.is_remote())
        .and_then(|project| crate::infra::git::resolve_existing_dir(&project.root_path));
    let is_worktree = is_worktree
        && has_git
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
        .unwrap_or_else(|| tr(locale, "General", "普通会话").to_string());
    let env_open = store.env_switcher_open;
    let proj_open = store.project_switcher_open;
    let branch_open = store.branch_switcher_open;
    let op_busy = store.worktree_op_in_flight;

    let env_popover = build_env_popover(
        app_state,
        exec_loc,
        remote_host.as_deref(),
        active_directory.clone(),
        env_open,
        locale,
        viewport_w,
        *palette,
    );
    let project_popover = build_project_popover(
        app_state,
        project_search_input,
        exec_loc,
        &project_name,
        is_no_project,
        active_directory,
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
            s.store.env_ssh_submenu_open = false;
            s.store.git_modal_open = true;
            s.refresh_live_git_diff(cx);
            cx.notify();
        });
    }));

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
        .w_full()
        .min_h(palette.controls.default_h)
        .px_2()
        .py_1()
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
                .flex_wrap()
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
    exec_loc: crate::domain::ExecutionLocationKind,
    remote_host: Option<&str>,
    directory: Option<PathBuf>,
    open: bool,
    locale: Locale,
    viewport_w: f32,
    palette: DesktopPalette,
) -> FloatingPopover {
    use crate::domain::ExecutionLocationKind;

    let app = app_state.clone();
    let st_open = app_state.clone();
    let is_remote = exec_loc == ExecutionLocationKind::RemoteSsh;

    let (leading, label, fg) = if is_remote {
        let host_label = remote_host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| ExecutionLocationKind::RemoteSsh.label_for(locale).to_owned());
        (
            Icon::new(LucideIcon::Globe)
                .size(palette.icon(13.0))
                .text_color(palette.accent)
                .into_any_element(),
            host_label,
            palette.accent,
        )
    } else {
        (
            Icon::new(LucideIcon::SquareTerminal)
                .size(palette.icon(13.0))
                .text_color(palette.text_secondary)
                .into_any_element(),
            ExecutionLocationKind::Local.label_for(locale).to_owned(),
            palette.text_secondary,
        )
    };

    let location_hint = if is_remote {
        match remote_host {
            Some(h) => format!(
                "{}：SSH ({h})",
                tr(locale, "Execution location", "执行位置")
            ),
            None => tr(
                locale,
                "Execution location: Remote SSH",
                "执行位置：远程 SSH",
            )
            .to_owned(),
        }
    } else {
        match &directory {
            Some(path) => format!(
                "{}：{}",
                tr(locale, "This Computer", "此电脑"),
                shorten_display_path(path),
            ),
            None => ExecutionLocationKind::Local.subtitle_for(locale).to_owned(),
        }
    };

    let trigger_btn = toolbar_select_trigger(
        "cmp-env-trigger",
        Some(leading),
        label,
        None,
        None,
        fg,
        Some(px(148.0)),
        &palette,
    )
    .tooltip(location_hint);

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
                        s.store.env_ssh_submenu_open =
                            s.store.draft_execution_location == ExecutionLocationKind::RemoteSsh;
                    } else {
                        s.store.env_ssh_submenu_open = false;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let (submenu_open, current_remote_host) = {
                let st = &app.read(cx).store;
                (st.env_ssh_submenu_open, st.draft_remote_host.clone())
            };
            let ssh_hosts = if submenu_open {
                crate::infra::ssh_config::discover_ssh_config_hosts()
            } else {
                Vec::new()
            };
            let scale_f = (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);
            let primary_w = px((176.0 * scale_f).min((viewport_w - 48.0).max(160.0)));
            let sub_w = (344.0 * scale_f).min((viewport_w - 220.0).max(260.0));

            let st_local = app.clone();
            let st_local_hover = app.clone();
            let st_remote_hover = app.clone();
            let st_remote_click = app.clone();
            let st_open_ssh = app.clone();
            let pop_local = pop.clone();
            let pop_ssh = pop.clone();
            let pop_bg = pop.clone();

            let primary_bubble = motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-env-panel")
                        .w(primary_w)
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .test_support()
                        .child(
                            h_flex()
                                .id("cmp-env-local")
                                .cursor_pointer()
                                .w_full()
                                .min_h(palette.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap_2()
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .bg(if !is_remote {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .active(|s| s.bg(palette.bg_row_active))
                                .on_hover(move |hovered, _, cx| {
                                    if *hovered && st_local_hover.read(cx).store.env_ssh_submenu_open
                                    {
                                        st_local_hover.update(cx, |s, cx| {
                                            s.store.env_ssh_submenu_open = false;
                                            cx.notify();
                                        });
                                    }
                                })
                                .on_click(move |_, window, cx| {
                                    st_local.update(cx, |s, cx| {
                                        s.store.set_draft_execution_location(
                                            ExecutionLocationKind::Local,
                                            None,
                                        );
                                        s.store.env_switcher_open = false;
                                        s.store.env_ssh_submenu_open = false;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                    pop_local.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::SquareTerminal)
                                        .size(palette.controls.icon_sm)
                                        .text_color(if !is_remote {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        }),
                                )
                                .child(
                                    crate::ui::controls::inline_label(
                                        ExecutionLocationKind::Local.label_for(locale),
                                        palette.fonts.xs,
                                        &palette,
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if !is_remote {
                                        gpui_kit::FontWeight::SEMIBOLD
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(palette.text_primary),
                                )
                                .when(!is_remote, |row| {
                                    row.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(palette.controls.icon_sm)
                                            .text_color(palette.accent),
                                    )
                                })
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id("cmp-env-remote-ssh")
                                .cursor_pointer()
                                .w_full()
                                .min_h(palette.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap_2()
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .bg(if is_remote {
                                    palette.bg_row_active
                                } else if submenu_open {
                                    palette.bg_row_hover
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .active(|s| s.bg(palette.bg_row_active))
                                .on_hover(move |hovered, _, cx| {
                                    if *hovered
                                        && !st_remote_hover.read(cx).store.env_ssh_submenu_open
                                    {
                                        st_remote_hover.update(cx, |s, cx| {
                                            s.store.env_ssh_submenu_open = true;
                                            cx.notify();
                                        });
                                    }
                                })
                                .on_click(move |_, _, cx| {
                                    st_remote_click.update(cx, |s, cx| {
                                        s.store.env_ssh_submenu_open = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Globe)
                                        .size(palette.controls.icon_sm)
                                        .text_color(if is_remote {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        }),
                                )
                                .child(
                                    crate::ui::controls::inline_label(
                                        ExecutionLocationKind::RemoteSsh.label_for(locale),
                                        palette.fonts.xs,
                                        &palette,
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if is_remote {
                                        gpui_kit::FontWeight::SEMIBOLD
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(palette.text_primary),
                                )
                                .when(is_remote, |row| {
                                    row.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(palette.icon(12.5))
                                            .text_color(palette.accent),
                                    )
                                })
                                .child(
                                    Icon::new(LucideIcon::ChevronRight)
                                        .size(palette.icon(12.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        ),
                    &palette,
                ),
                "anim-pop-env-switcher",
                Placement::Top,
            );

            h_flex()
                .items_end()
                .on_mouse_down(gpui_kit::MouseButton::Left, move |_, window, cx| {
                    pop_bg.update(cx, |p, cx| p.dismiss(window, cx));
                })
                .child(primary_bubble)
                .when(submenu_open, |container| {
                    let has_hosts = !ssh_hosts.is_empty();
                    let submenu_card = motion::animate_popover_for(
                        crate::ui::controls::style_floating_bubble(
                            v_flex()
                                .id("cmp-env-ssh-submenu")
                                .w(px(sub_w))
                                .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                .gap(px(2.0))
                                .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .test_support()
                                .when(has_hosts, |sub| {
                                    sub.child(crate::ui::controls::bubble_section_heading(
                                        tr(locale, "SSH Hosts", "SSH 主机"),
                                        &palette,
                                    ))
                                    .child(
                                        v_flex()
                                            .id("cmp-env-ssh-host-list")
                                            .max_h(px(224.0))
                                            .overflow_y_scrollbar()
                                            .gap(px(2.0))
                                            .children(ssh_hosts.into_iter().enumerate().map(
                                                |(idx, entry)| {
                                                    let alias = entry.alias.clone();
                                                    let detail = entry.display_detail();
                                                    let distinct_detail = (!detail.is_empty()
                                                        && detail != alias)
                                                        .then_some(detail);
                                                    let tip = match &distinct_detail {
                                                        Some(d) => format!("{alias} · {d}"),
                                                        None => alias.clone(),
                                                    };
                                                    let trailing_meta =
                                                        distinct_detail.map(Into::into);
                                                    let active_host = is_remote
                                                        && current_remote_host.as_deref()
                                                            == Some(alias.as_str());
                                                    let st_h = app.clone();
                                                    let pop_h = pop.clone();
                                                    crate::ui::controls::bubble_menu_row(
                                                        ElementId::Name(
                                                            format!("cmp-env-ssh-host-{idx}")
                                                                .into(),
                                                        ),
                                                        Some(
                                                            Icon::new(LucideIcon::Terminal)
                                                                .size(palette.controls.icon_sm)
                                                                .text_color(if active_host {
                                                                    palette.accent
                                                                } else {
                                                                    palette.text_muted
                                                                })
                                                                .into_any_element(),
                                                        ),
                                                        entry.alias,
                                                        trailing_meta,
                                                        Some(tip),
                                                        active_host,
                                                        None,
                                                        &palette,
                                                        move |window, cx| {
                                                            let h = alias.clone();
                                                            st_h.update(cx, |s, cx| {
                                                                s.store
                                                                    .set_draft_execution_location(
                                                                        ExecutionLocationKind::RemoteSsh,
                                                                        Some(h),
                                                                    );
                                                                s.store.env_switcher_open = false;
                                                                s.store.env_ssh_submenu_open =
                                                                    false;
                                                                cx.notify();
                                                            });
                                                            pop_h.update(cx, |p, cx| {
                                                                p.dismiss(window, cx);
                                                            });
                                                        },
                                                    )
                                                },
                                            )),
                                    )
                                    .child(crate::ui::controls::bubble_divider(&palette))
                                })
                                .when(!has_hosts, |sub| {
                                    sub.child(
                                        div()
                                            .px(px(9.0))
                                            .py_1p5()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "No hosts in ~/.ssh/config",
                                                "~/.ssh/config 中暂无主机",
                                            )),
                                    )
                                    .child(crate::ui::controls::bubble_divider(&palette))
                                })
                                .child(crate::ui::controls::bubble_menu_row(
                                    "cmp-env-open-ssh-modal",
                                    Some(
                                        Icon::new(LucideIcon::Plus)
                                            .size(palette.controls.icon_sm)
                                            .text_color(palette.text_secondary)
                                            .into_any_element(),
                                    ),
                                    tr(locale, "Connect SSH host…", "连接 SSH 主机…"),
                                    None,
                                    None,
                                    false,
                                    None,
                                    &palette,
                                    move |window, cx| {
                                        st_open_ssh.update(cx, |s, cx| {
                                            s.store.env_switcher_open = false;
                                            s.store.env_ssh_submenu_open = false;
                                            s.open_remote_ssh_modal(cx);
                                        });
                                        pop_ssh.update(cx, |p, cx| p.dismiss(window, cx));
                                    },
                                )),
                            &palette,
                        ),
                        "anim-pop-env-ssh-sub",
                        Placement::Right,
                    );
                    container.child(div().pl(px(6.0)).child(submenu_card))
                })
        })
}

#[allow(clippy::too_many_arguments)]
fn build_project_popover(
    app_state: &Entity<AppState>,
    project_search_input: &Entity<InputState>,
    exec_loc: crate::domain::ExecutionLocationKind,
    project_name: &str,
    is_no_project: bool,
    active_directory: Option<PathBuf>,
    open: bool,
    locale: Locale,
    viewport_w: f32,
    palette: DesktopPalette,
) -> FloatingPopover {
    use crate::domain::ExecutionLocationKind;

    let app = app_state.clone();
    let st_open = app_state.clone();
    let search_in = project_search_input.clone();
    let is_remote = exec_loc == ExecutionLocationKind::RemoteSsh;
    let max_trigger_w = if viewport_w < 1120.0 {
        px(136.0)
    } else {
        px(188.0)
    };
    let trigger_icon = if is_no_project {
        LucideIcon::MessageSquare
    } else {
        LucideIcon::Folder
    };
    let trigger_fg = palette.text_secondary;
    let trigger_tip = if is_no_project {
        active_directory.as_deref().map(|dir| {
            format!(
                "{} · {}",
                tr(locale, "Isolated session directory", "独立会话目录"),
                dir.display(),
            )
        })
    } else {
        Some(project_name.to_string())
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-project-trigger",
        Some(
            Icon::new(trigger_icon)
                .size(palette.icon(13.0))
                .text_color(trigger_fg)
                .into_any_element(),
        ),
        project_name.to_string(),
        None,
        None,
        trigger_fg,
        Some(max_trigger_w),
        &palette,
    )
    .when_some(trigger_tip, gpui_kit::component::button::Button::tooltip);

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
                        s.store.env_ssh_submenu_open = false;
                        s.store.branch_switcher_open = false;
                    } else {
                        s.store.project_switcher_query.clear();
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, window, cx| {
            let pop = cx.entity();
            let scale_f = (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);
            let proj_pop_w = (280.0 * scale_f)
                .min((f32::from(window.viewport_size().width) - 24.0).max(220.0));
            let store = &app.read(cx).store;
            let active_proj_id = store.active_project().map(|p| p.id.clone());
            let raw_query = store.project_switcher_query.clone();
            let query_lower = raw_query.trim().to_ascii_lowercase();
            let projects: Vec<(String, String, String, Option<String>)> = store
                .user_projects()
                .filter(|p| p.is_remote() == is_remote)
                .filter(|p| {
                    query_lower.is_empty()
                        || p.name.to_ascii_lowercase().contains(&query_lower)
                        || p.root_path.to_ascii_lowercase().contains(&query_lower)
                })
                .map(|p| {
                    let remote_host = p
                        .remote_host_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                        .map(ToOwned::to_owned);
                    let short_path = if let Some(host) = &remote_host {
                        format!("{host} · {}", p.root_path)
                    } else {
                        shorten_display_path(std::path::Path::new(&p.root_path))
                    };
                    (p.id.clone(), p.name.clone(), short_path, remote_host)
                })
                .collect();
            let mut project_name_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for (_, name, _, _) in &projects {
                *project_name_counts.entry(name.clone()).or_insert(0) += 1;
            }

            let st_new_proj = app.clone();
            let st_open_dir = app.clone();
            let st_open_remote = app.clone();
            let st_no_proj = app.clone();
            let st_clear_q = app.clone();
            let search_clear_in = search_in.clone();
            let pop_new = pop.clone();
            let pop_dir = pop.clone();
            let pop_remote = pop.clone();
            let pop_no_proj = pop.clone();

            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-project-panel")
                        .w(px(proj_pop_w))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .test_support()
                        // Search bar (Local mode, borderless header matching Branch Switcher)
                        .when(!is_remote, |col| {
                            col.child(
                                h_flex()
                                    .id("cmp-proj-search")
                                    .w_full()
                                    .h(px(30.0))
                                    .px(px(9.0))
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
                                        div().flex_1().min_w_0().child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(&search_in)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .small(),
                                                &search_in,
                                                &app,
                                            ),
                                        ),
                                    )
                                    .when(!raw_query.is_empty(), |row| {
                                        row.child(
                                            h_flex()
                                                .id("cmp-proj-search-clear")
                                                .cursor_pointer()
                                                .size(px(20.0))
                                                .rounded_md()
                                                .items_center()
                                                .justify_center()
                                                .hover(|s| s.bg(palette.bg_row_hover))
                                                .on_click(move |_, window, cx| {
                                                    search_clear_in.update(cx, |i, cx| {
                                                        i.set_value("", window, cx);
                                                    });
                                                    st_clear_q.update(cx, |s, cx| {
                                                        s.store.project_switcher_query.clear();
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::X)
                                                        .size(palette.icon(12.0))
                                                        .text_color(palette.text_muted),
                                                ),
                                        )
                                    }),
                            )
                            // Primary action: 新建项目 (Create Project modal)
                            .child(crate::ui::controls::bubble_menu_row(
                                "cmp-proj-new-project",
                                Some(
                                    Icon::new(LucideIcon::FolderPlus)
                                        .size(palette.controls.icon_sm)
                                        .text_color(palette.text_secondary)
                                        .into_any_element(),
                                ),
                                tr(locale, "New project", "新建项目"),
                                None,
                                None,
                                false,
                                None,
                                &palette,
                                move |window, cx| {
                                    st_new_proj.update(cx, |s, cx| {
                                        s.store.project_switcher_open = false;
                                        s.store.new_project_modal =
                                            crate::state::NewProjectModalState {
                                                open: true,
                                                source_location: ExecutionLocationKind::Local,
                                                source_folder: None,
                                                remote_host: None,
                                                error: None,
                                            };
                                        cx.notify();
                                    });
                                    pop_new.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            ))
                            // Secondary action: Open existing local folder
                            .child(crate::ui::controls::bubble_menu_row(
                                "cmp-proj-open-folder",
                                Some(
                                    Icon::new(LucideIcon::FolderOpen)
                                        .size(palette.controls.icon_sm)
                                        .text_color(palette.text_secondary)
                                        .into_any_element(),
                                ),
                                tr(locale, "Open local folder…", "打开本地文件夹…"),
                                None,
                                None,
                                false,
                                None,
                                &palette,
                                move |window, cx| {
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
                                },
                            ))
                            .when(!projects.is_empty(), |c| {
                                c.child(crate::ui::controls::bubble_divider(&palette))
                            })
                        })
                        // Project list (local or remote depending on active execution location)
                        .when(projects.is_empty(), |col| {
                            col.child(
                                div()
                                    .px(px(9.0))
                                    .py_2()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(if is_remote {
                                        tr(locale, "No remote projects", "暂无远程项目")
                                    } else if !query_lower.is_empty() {
                                        tr(locale, "No matching projects", "未找到匹配项目")
                                    } else {
                                        tr(locale, "No projects yet", "暂无项目")
                                    }),
                            )
                        })
                        .when(!projects.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .id("cmp-project-list")
                                    .max_h(px(220.0))
                                    .overflow_y_scrollbar()
                                    .gap(px(2.0))
                                    .children(projects.into_iter().enumerate().map(
                                        |(idx, (pid, name, short_path, remote_host))| {
                                            let is_active =
                                                active_proj_id.as_deref() == Some(pid.as_str());
                                            let is_dup_name = project_name_counts
                                                .get(&name)
                                                .copied()
                                                .unwrap_or(0)
                                                > 1;
                                            let trailing_meta = if let Some(host) = remote_host {
                                                Some(host.into())
                                            } else if is_dup_name {
                                                Some(short_path.clone().into())
                                            } else {
                                                None
                                            };
                                            let st_pick = app.clone();
                                            let pop_pick = pop.clone();
                                            crate::ui::controls::bubble_menu_row(
                                                ElementId::Name(
                                                    format!("cmp-proj-item-{idx}").into(),
                                                ),
                                                Some(
                                                    Icon::new(LucideIcon::Folder)
                                                        .size(palette.controls.icon_sm)
                                                        .text_color(if is_active {
                                                            palette.accent
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .into_any_element(),
                                                ),
                                                name,
                                                trailing_meta,
                                                Some(short_path),
                                                is_active,
                                                None,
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
                        })
                        // Remote SSH actions (when Remote SSH execution location is active)
                        .when(is_remote, |col| {
                            col.child(crate::ui::controls::bubble_divider(&palette))
                                .child(crate::ui::controls::bubble_menu_row(
                                    "cmp-proj-open-remote",
                                    Some(
                                        Icon::new(LucideIcon::FolderPlus)
                                            .size(palette.controls.icon_sm)
                                            .text_color(palette.text_secondary)
                                            .into_any_element(),
                                    ),
                                    tr(
                                        locale,
                                        "New / Open Remote Project…",
                                        "新建 / 打开远程项目…",
                                    ),
                                    None,
                                    None,
                                    false,
                                    None,
                                    &palette,
                                    move |window, cx| {
                                        st_open_remote.update(cx, |s, cx| {
                                            s.store.project_switcher_open = false;
                                            s.open_remote_ssh_modal(cx);
                                        });
                                        pop_remote.update(cx, |p, cx| p.dismiss(window, cx));
                                    },
                                ))
                        })
                        // Pinned bottom row: 普通会话（不挂载固定项目，独立临时工作区 ~/.qioqio/workspaces/<thread_id>）
                        .child(crate::ui::controls::bubble_divider(&palette))
                        .child(crate::ui::controls::bubble_menu_row(
                            "cmp-proj-no-project",
                            Some(
                                Icon::new(LucideIcon::MessageSquare)
                                    .size(palette.controls.icon_sm)
                                    .text_color(if is_no_project {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    })
                                    .into_any_element(),
                            ),
                            tr(locale, "General (No Project)", "普通会话（不挂载项目）"),
                            None,
                            Some(
                                tr(
                                    locale,
                                    "Use an isolated clean workspace under ~/.qioqio/workspaces/",
                                    "在 ~/.qioqio/workspaces/ 下分配独立干净会话目录",
                                )
                                .to_owned(),
                            ),
                            is_no_project,
                            None,
                            &palette,
                            move |window, cx| {
                                st_no_proj.update(cx, |s, cx| {
                                    s.store.switch_active_thread_to_no_project();
                                    cx.notify();
                                });
                                pop_no_proj.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        )),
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
    .tooltip(format!("{} · {branch_label}", tr(locale, "Switch Git branch", "切换 Git 分支")));

    let scale_f = (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);
    let pop_w = (344.0 * scale_f).min((viewport_w - 24.0).max(280.0));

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
                        s.store.env_ssh_submenu_open = false;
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
        .content(move |_, window, cx| {
            let pop = cx.entity();
            let worktree_name = window.use_keyed_state(
                "cmp-new-isolated-worktree-name",
                cx,
                |window, cx| {
                    InputState::new(window, cx)
                        .placeholder(tr(locale, "Optional branch name", "分支名（可选）"))
                },
            );
            let name_for_create = worktree_name.clone();
            let wt_input_app = app.clone();
            let st_wt = app.clone();
            let pop_wt = pop.clone();
            let store = &app.read(cx).store;
            let wt_root_short = shorten_display_path(&store.config.resolve_worktree_root_dir());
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
            let branch_list_max_h = px((if is_worktree && has_any_linked_wt {
                58.0
            } else if has_any_linked_wt {
                86.0
            } else if is_worktree {
                114.0
            } else {
                168.0
            }) * scale_f);
            let prev_wt_max_h = px(88.0 * scale_f);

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
                                .px(px(9.0))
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
                                .px(px(9.0))
                                .pt_1()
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
                                .gap(px(2.0))
                                .when(filtered_branches.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .px(px(9.0))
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
                                            let tip = match locale {
                                                Locale::EnUs => {
                                                    format!("Checked out in {short_wt}")
                                                }
                                                Locale::ZhCn => {
                                                    format!("已在 {short_wt} 检出")
                                                }
                                            };
                                            return crate::ui::controls::bubble_menu_row(
                                                ElementId::Name(
                                                    format!("cmp-branch-item-{idx}").into(),
                                                ),
                                                Some(
                                                    Icon::new(LucideIcon::GitFork)
                                                        .size(palette.controls.icon_sm)
                                                        .text_color(palette.text_muted)
                                                        .into_any_element(),
                                                ),
                                                branch,
                                                Some(tr(locale, "Worktree", "Worktree").into()),
                                                Some(tip),
                                                false,
                                                None,
                                                &palette,
                                                move |window, cx| {
                                                    let target = wt.clone();
                                                    st_pick.update(cx, |s, cx| {
                                                        s.attach_existing_worktree_live(target, cx);
                                                    });
                                                    pop_pick
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                },
                                            );
                                        }

                                        crate::ui::controls::bubble_menu_row(
                                            ElementId::Name(
                                                format!("cmp-branch-item-{idx}").into(),
                                            ),
                                            Some(
                                                Icon::new(LucideIcon::GitBranch)
                                                    .size(palette.controls.icon_sm)
                                                    .text_color(if is_current {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .into_any_element(),
                                            ),
                                            branch,
                                            None,
                                            None,
                                            is_current,
                                            None,
                                            &palette,
                                            move |window, cx| {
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
                                            },
                                        )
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
                                .w_full()
                                .min_h(palette.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap_2()
                                .items_center()
                                .map(crate::ui::controls::style_menu_row)
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .active(|s| s.bg(palette.bg_row_active))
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
                                        .size(palette.controls.icon_sm)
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
                            crate::ui::controls::bubble_menu_row(
                                "cmp-branch-create-btn",
                                Some(
                                    Icon::new(LucideIcon::Plus)
                                        .size(palette.controls.icon_sm)
                                        .text_color(palette.text_secondary)
                                        .into_any_element(),
                                ),
                                tr(
                                    locale,
                                    "Create & checkout new branch…",
                                    "创建并检出新分支…",
                                ),
                                None,
                                None,
                                false,
                                None,
                                &palette,
                                move |_, cx| {
                                    st_open_create.update(cx, |s, cx| {
                                        s.store.branch_create_mode = true;
                                        cx.notify();
                                    });
                                },
                            )
                        })
                        // 5b. Isolated Worktree creation (unified inside Branch & Worktree Switcher)
                        .child(crate::ui::controls::bubble_divider(&palette))
                        .child(crate::ui::controls::bubble_section_heading(
                            tr(locale, "Isolated Worktree", "隔离 Worktree"),
                            &palette,
                        ))
                        .child(
                            h_flex()
                                .px(px(9.0))
                                .pb_1()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id("cmp-wt-name")
                                        .flex_1()
                                        .min_w_0()
                                        .test_support()
                                        .child(
                                            crate::ui::context_menu::with_input_edit_context_menu(
                                                Input::new(&worktree_name).small(),
                                                &worktree_name,
                                                &wt_input_app,
                                            ),
                                        ),
                                )
                                .child(
                                    action_button(
                                        "cmp-wt-create-new",
                                        tr(locale, "New Worktree", "新建 Worktree"),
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
                        .child(
                            div()
                                .px(px(9.0))
                                .pb_0p5()
                                .truncate()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(wt_root_short),
                        )
                        // 6. Previous Worktrees (Antigravity-style discovery & quick cleanup)
                        .when(has_any_linked_wt, |col| {
                            col.child(crate::ui::controls::bubble_divider(&palette))
                                .child(
                                    h_flex()
                                        .id("cmp-wt-previous-header")
                                        .px(px(9.0))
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
                                        .gap(px(2.0))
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
                        .child(crate::ui::controls::bubble_menu_row(
                            "cmp-branch-open-git-modal",
                            Some(
                                Icon::new(LucideIcon::GitPullRequest)
                                    .size(palette.controls.icon_sm)
                                    .text_color(palette.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(
                                locale,
                                "Commit, Push & Pull Request…",
                                "提交、推送与 Pull Request…",
                            ),
                            None,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                st_git_modal.update(cx, |s, cx| {
                                    s.store.branch_switcher_open = false;
                                    s.store.git_modal_open = true;
                                    s.refresh_live_git_diff(cx);
                                    cx.notify();
                                });
                                pop_modal.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        )),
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
    let tip = if wt.prunable {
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
        .w_full()
        .min_h(palette.controls.compact_h)
        .cursor_pointer()
        .px(px(9.0))
        .py(px(4.5))
        .gap_2()
        .items_center()
        .map(crate::ui::controls::style_menu_row)
        .bg(if is_attached {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| s.bg(palette.bg_row_hover))
        .active(|s| s.bg(palette.bg_row_active))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(move |_, window, cx| {
            let target = wt_for_attach.clone();
            st_attach.update(cx, |s, cx| {
                s.attach_existing_worktree_live(target, cx);
            });
            pop_attach.update(cx, |p, cx| p.dismiss(window, cx));
        })
        .child(
            Icon::new(LucideIcon::GitFork)
                .size(palette.controls.icon_sm)
                .text_color(if is_attached {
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
                .font_weight(if is_attached {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(palette.text_primary)
                .child(title),
        )
        .when(wt.prunable, |r| {
            r.child(
                div()
                    .flex_shrink_0()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.warning)
                    .child(tr(locale, "missing", "缺失")),
            )
        })
        .when(is_attached, |r| {
            r.child(
                Icon::new(LucideIcon::Check)
                    .size(palette.controls.icon_sm)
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
