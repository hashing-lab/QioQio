use crate::ui::thread_confirmation::{ThreadAction, request_thread_action};
use super::super::*;

pub(super) fn render_settings_git_worktrees_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let projects_snapshot: Vec<crate::domain::Project> = store.user_projects().cloned().collect();
    let threads_snapshot = store.threads.clone();
    let linked_worktrees: Vec<crate::infra::git::GitWorktreeInfo> = store
        .git_worktrees
        .iter()
        .filter(|wt| !wt.is_main)
        .cloned()
        .collect();
    let effective_wt_root =
        crate::infra::git::shorten_display_path(&cfg.resolve_worktree_root_dir());
    let has_custom_wt_root = cfg.worktree_root_dir.is_some();

    let st_adaptive = app_state.clone();
    let st_wt_pick = app_state.clone();
    let st_wt_reset = app_state.clone();
    v_flex()
        .gap_5()
        .child(flat_section_heading(
            tr(locale, "Workspace & Git", "工作区与 Git"),
            Some(tr(
                locale,
                "Defaults used when creating new threads, isolated Git worktrees, and M6 adaptive Harness routing.",
                "新建对话、创建隔离 Git worktree 与启用 M6 自适应 Harness 路由时的默认配置。",
            )),
            palette,
        ))
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(flat_info_row(
                    tr(locale, "Default agent", "默认 Agent"),
                    cfg.default_agent_backend.display_name(),
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Default model", "默认模型"),
                    &cfg.default_model_id,
                    palette,
                ))
                .child(flat_info_row(
                    tr(
                        locale,
                        "Default reasoning effort",
                        "默认推理深度",
                    ),
                    cfg.default_reasoning_effort.label_for(locale),
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Default work mode", "默认执行模式"),
                    cfg.default_work_mode.label_for(locale),
                    palette,
                ))
                .child(flat_info_row(
                    tr(
                        locale,
                        "Worktree branch prefix",
                        "Worktree 分支前缀",
                    ),
                    &cfg.worktree_prefix,
                    palette,
                ))
                .child(
                    h_flex()
                        .id("set-wt-root-row")
                        .w_full()
                        .min_w_0()
                        .py_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .test_support()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Worktree storage directory",
                                            "Worktree 存储目录",
                                        )),
                                )
                                .child(
                                    div()
                                        .id("set-wt-root-path")
                                        .truncate()
                                        .text_size(palette.fs(12.0))
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted)
                                        .child(effective_wt_root)
                                        .test_support(),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .when(has_custom_wt_root, |row| {
                                    row.child(
                                        action_button(
                                            "set-wt-root-reset",
                                            tr(locale, "Reset", "恢复默认"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_wt_reset.update(cx, |s, cx| {
                                                s.store.set_worktree_root_dir(None);
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(
                                                        locale,
                                                        "Reset worktree directory to default",
                                                        "已恢复默认 Worktree 存储目录",
                                                    ),
                                                    None,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        "set-wt-root-pick",
                                        tr(locale, "Choose Folder", "选择文件夹"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::FolderOpen))
                                    .on_click(move |_, _, cx| {
                                        let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some(
                                                tr(
                                                    locale,
                                                    "Select root folder for Git worktrees",
                                                    "选择 Git Worktree 根目录",
                                                )
                                                .into(),
                                            ),
                                        });
                                        let weak = st_wt_pick.downgrade();
                                        cx.spawn(async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await
                                                && let Some(dir) = paths.into_iter().next()
                                            {
                                                let dir_str = dir.display().to_string();
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.store.set_worktree_root_dir(Some(
                                                        dir_str.clone(),
                                                    ));
                                                    s.store.push_toast(
                                                        ToastLevel::Success,
                                                        tr(
                                                            locale,
                                                            "Updated worktree directory",
                                                            "已更新 Worktree 存储目录",
                                                        ),
                                                        Some(dir_str),
                                                    );
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    }),
                                ),
                        ),
                )
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Adaptive Harness routing (M6)",
                        "自适应 Harness 路由 (M6)",
                    ),
                    tr(
                        locale,
                        "Defers heavy hook plugins on lightweight read-only prompts while keeping security guards and KV-cache prefixes intact.",
                        "在轻量只读提示词下延后加载重型钩子插件，同时完整保留安全校验与 KV 缓存前缀。",
                    ),
                    "set-adaptive-routing",
                    cfg.adaptive_plugin_routing,
                    palette,
                    move |val, cx| {
                        st_adaptive.update(cx, |s, cx| {
                            s.store.set_adaptive_plugin_routing(val);
                            cx.notify();
                        });
                    },
                )),
        )
        .when(!linked_worktrees.is_empty(), |col| {
            let wt_count = linked_worktrees.len();
            col.child(
                v_flex()
                    .id("set-worktrees-section")
                    .gap_3()
                    .test_support()
                    .child(flat_section_heading(
                        tr(locale, "Active Git Worktrees", "当前活跃 Worktrees"),
                        Some(tr(
                            locale,
                            "Isolated Git worktrees discovered for the active repository via `git worktree list`.",
                            "通过 `git worktree list` 实时发现的当前仓库隔离工作树。",
                        )),
                        palette,
                    ))
                    .child(
                        settings_group_card(palette).children(
                            linked_worktrees.into_iter().enumerate().map(|(idx, wt)| {
                                let is_last = idx + 1 == wt_count;
                                let title = wt.branch.clone().unwrap_or_else(|| {
                                    wt.path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("worktree")
                                        .to_string()
                                });
                                let short_path = crate::infra::git::shorten_display_path(&wt.path);
                                let rm_path = wt.path.clone();
                                let rm_branch = wt.branch.clone();
                                let st_rm = app_state.clone();
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .py_3()
                                    .gap_3()
                                    .items_center()
                                    .when(!is_last, |r| {
                                        r.border_b_1().border_color(palette.border_subtle)
                                    })
                                    .child(
                                        Icon::new(LucideIcon::GitFork)
                                            .size(palette.icon(15.0))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fs(13.5))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fs(12.0))
                                                    .font_family(palette.mono_font_family)
                                                    .text_color(palette.text_muted)
                                                    .child(short_path),
                                            ),
                                    )
                                    .child(
                                        action_button(
                                            ElementId::Name(format!("set-wt-rm-{idx}").into()),
                                            tr(locale, "Remove", "移除"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let p = rm_path.clone();
                                            let b = rm_branch.clone();
                                            st_rm.update(cx, |s, cx| {
                                                s.remove_worktree_by_path_live(p, b, cx);
                                            });
                                        }),
                                    )
                            }),
                        ),
                    ),
            )
        })
        .child({
            let st_proj_add = app_state.clone();
            let can_remove_any = !projects_snapshot.is_empty();
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(flat_section_heading(
                            tr(locale, "Workspace Projects", "工作区项目"),
                            Some(tr(
                                locale,
                                "Projects shown in the sidebar project filter and thread creation menu.",
                                "用于侧边栏项目筛选器与新建对话的工作区目录。",
                            )),
                            palette,
                        ))
                        .child(
                            action_button(
                                "set-proj-add",
                                t(locale, UiText::SidebarAddProject),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FolderPlus))
                            .on_click(move |_, _, cx| {
                                    st_proj_add.update(cx, |s, cx| {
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
                                }),
                        ),
                )
                .child(
                    settings_group_card(palette).children(
                        projects_snapshot.iter().enumerate().map(|(idx, proj)| {
                            let pid = proj.id.clone();
                            let thread_count = threads_snapshot
                                .iter()
                                .filter(|t| !t.archived && t.project_id == proj.id)
                                .count();
                            let is_last = idx + 1 == projects_snapshot.len();
                            let st_rm = app_state.clone();
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .gap_3()
                                .items_center()
                                .when(!is_last, |r| {
                                    r.border_b_1().border_color(palette.border_subtle)
                                })
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(15.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(13.5))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(proj.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(format!(
                                                    "{} · {} {}",
                                                    proj.root_path,
                                                    thread_count,
                                                    tr(locale, "threads", "个对话")
                                                )),
                                        ),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-proj-rm-{}", proj.id).into(),
                                        ),
                                        tr(locale, "Remove", "移除"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(!can_remove_any)
                                    .on_click(move |_, _, cx| {
                                        st_rm.update(cx, |s, cx| {
                                            let Some(project) = s.store.projects.iter().find(|p| p.id == pid) else {
                                                return;
                                            };
                                            s.store.delete_confirm_modal = Some(crate::state::DeleteConfirmTarget::Project {
                                                id: pid.clone(),
                                                name: project.name.clone(),
                                                thread_count: s.store.threads.iter().filter(|t| t.project_id == pid).count(),
                                            });
                                            cx.notify();
                                        });
                                    }),
                                )
                        }),
                    ),
                )
        })
        .child({
            let mut archived_threads: Vec<crate::domain::Thread> = threads_snapshot
                .iter()
                .filter(|t| t.archived)
                .cloned()
                .collect();
            archived_threads.sort_by(|a, b| {
                b.archived_at_ms
                    .cmp(&a.archived_at_ms)
                    .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
            });
            let archived_count = archived_threads.len();
            let st_restore_all = app_state.clone();
            let archived_ids_all: Vec<String> =
                archived_threads.iter().map(|t| t.id.clone()).collect();

            v_flex()
                .id("set-archived-section")
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(flat_section_heading(
                            tr(locale, "Archived Chats", "已归档对话"),
                            Some(tr(
                                locale,
                                "Non-destructively hidden from the sidebar. Restore any chat back to its project at any time.",
                                "已从侧栏收纳的对话，完整保留历史记录，可随时恢复回原项目或彻底删除。",
                            )),
                            palette,
                        ))
                        .when(archived_count > 1, |row| {
                            row.child(
                                action_button(
                                    "set-archived-restore-all",
                                    tr(locale, "Restore all", "全部恢复"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ArchiveRestore))
                                .on_click(move |_, _, cx| {
                                    let ids = archived_ids_all.clone();
                                    st_restore_all.update(cx, |s, cx| {
                                        for id in &ids {
                                            s.store.unarchive_thread(id);
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                .child(if archived_threads.is_empty() {
                    settings_group_card(palette)
                        .child(
                            div()
                                .py_4()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No archived chats.",
                                    "暂无已归档对话。",
                                )),
                        )
                        .into_any_element()
                } else {
                    settings_group_card(palette)
                        .children(archived_threads.into_iter().enumerate().map(|(idx, th)| {
                            let is_last = idx + 1 == archived_count;
                            let tid_restore = th.id.clone();
                            let pal_delete = *palette;
                            let tid_delete = th.id.clone();
                            let st_restore = app_state.clone();
                            let st_delete = app_state.clone();
                            let proj_name = projects_snapshot
                                .iter()
                                .find(|p| p.id == th.project_id)
                                .map(|p| p.name.as_str())
                                .unwrap_or("workspace")
                                .to_owned();

                            h_flex()
                                .id(ElementId::Name(format!("set-arch-row-{}", th.id).into()))
                                .w_full()
                                .min_w_0()
                                .py_2p5()
                                .gap_3()
                                .items_center()
                                .when(!is_last, |r| {
                                    r.border_b_1().border_color(palette.border_subtle)
                                })
                                .child(
                                    Icon::new(LucideIcon::Archive)
                                        .size(palette.icon(14.5))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(th.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(proj_name),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-arch-restore-{}", th.id).into(),
                                                ),
                                                tr(locale, "Restore", "恢复"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let id = tid_restore.clone();
                                                st_restore.update(cx, |s, cx| {
                                                    s.store.unarchive_thread(&id);
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-arch-del-{}", th.id).into(),
                                                ),
                                                tr(locale, "Delete", "删除"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                request_thread_action(&st_delete, &tid_delete, ThreadAction::Delete, pal_delete, window, cx);
                                            }),
                                        ),
                                )
                                .test_support()
                        }))
                        .into_any_element()
                })
                .test_support()
        })
        .into_any_element()

}

pub(super) fn render_settings_storage_toml_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let diag_checks = store.live_diagnostics_checks.clone();
    let diag_running = store.live_diagnostics_running;
    let diag_err = store.live_diagnostics_error.clone();
    let config_path_str = store.config_path.display().to_string();
    let db_label = store.db.path_label();
    let st_dev_tools = app_state.clone();
    let st_diag = app_state.clone();

    v_flex()
        .gap_6()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(flat_section_heading(
                    tr(
                        locale,
                        "Diagnostics & Advanced",
                        "诊断与高级设置",
                    ),
                    Some(tr(
                        locale,
                        "Live self-checks, internal service endpoints, local storage paths, and developer tools.",
                        "实时系统自检、内部服务端点、本地存储路径与开发者调试工具。",
                    )),
                    palette,
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child({
                            let st_doc = app_state.clone();
                            action_button(
                                "set-diag-doctor",
                                tr(
                                    locale,
                                    "Run Harness Doctor",
                                    "运行 Harness 体检",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_doc.update(cx, |s, cx| {
                                    s.run_harness_doctor(cx);
                                });
                            })
                        })
                        .child(
                            action_button(
                                "set-diag-run",
                                if diag_running {
                                    tr(locale, "Running…", "检测中…")
                                } else {
                                    tr(
                                        locale,
                                        "Run Gateway Checks",
                                        "运行网关检查",
                                    )
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_diag.update(cx, |s, cx| {
                                        s.run_gateway_diagnostics(cx);
                                    });
                                }),
                        ),
                ),
        )
        .when_some(store.live_harness_doctor_error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(palette.fs(12.0))
                    .text_color(palette.danger)
                    .child(err),
            )
        })
        .when_some(store.live_harness_doctor.clone(), |col, doc| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(flat_info_row(
                        tr(locale, "Auth Authority", "认证授权源"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}（{} 个网关供应商）",
                                doc.auth_authority, doc.registered_providers
                            ),
                            Locale::EnUs => format!(
                                "{} ({} gateway providers)",
                                doc.auth_authority, doc.registered_providers
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "qioqiod Daemon", "qioqiod 守护进程"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{} · {} 个托管会话",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                            Locale::EnUs => format!(
                                "{} · {} hosted sessions",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "ACP Adapters", "ACP 适配器"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}/{} 已就绪 ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                            Locale::EnUs => format!(
                                "{}/{} on PATH ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                        },
                        palette,
                    )),
            )
        })
        .child({
            let events = store.active_thread_session_events();
            v_flex()
                .when(!events.is_empty(), |col| {
                    col.gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "当前对话事件树（{} 条事件）",
                                        events.len()
                                    ),
                                    Locale::EnUs => format!(
                                        "Active Thread Event Tree ({} events)",
                                        events.len()
                                    ),
                                }),
                        )
                        .children(events.into_iter().rev().take(6).map(|ev| {
                            let eid = ev.event_id.clone();
                            let st_rw = app_state.clone();
                            h_flex()
                                .py_1()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(format!(
                                            "[{}] {}",
                                            ev.kind, ev.preview
                                        )),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("ev-rewind-{}", ev.event_id).into(),
                                        ),
                                        tr(
                                            locale,
                                            "Rewind here",
                                            "回退至此",
                                        ),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let target = eid.clone();
                                        st_rw.update(cx, |s, cx| {
                                            s.store.rewind_active_thread_to_event(&target);
                                            cx.notify();
                                        });
                                    }),
                                )
                        }))
                })
        })
        .children(diag_err.map(|err| {
            div()
                .text_size(palette.fs(12.0))
                .text_color(palette.danger)
                .child(err)
        }))
        .when(!diag_checks.is_empty(), |col| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .children(diag_checks.into_iter().map(|chk| {
                        h_flex()
                            .py_2p5()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.0))
                                            .text_color(palette.text_primary)
                                            .child(chk.title),
                                    )
                                    .when_some(chk.detail, |c, d| {
                                        c.child(
                                            div()
                                                .text_size(palette.fs(11.5))
                                                .text_color(palette.text_muted)
                                                .child(d),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(if chk.ok {
                                        palette.success
                                    } else {
                                        palette.warning
                                    })
                                    .child(if chk.ok {
                                        tr(locale, "OK", "正常")
                                    } else {
                                        tr(locale, "Check", "需检查")
                                    }),
                            )
                    })),
            )
        })
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(super::super::details::Details::new(
                    "set-diag-runtime-paths",
                    tr(locale, "Service & storage details", "服务和存储详情"),
                    v_flex()
                        .child(flat_info_row(
                            tr(locale, "Service internals", "服务内部状态"),
                            &match &live_status {
                                Some(st) => match locale {
                                    Locale::ZhCn => format!(
                                        "阶段: {:?} · 网关 :{} · 前端 :{} · 代理: {:?}",
                                        st.phase,
                                        st.gateway.port,
                                        st.frontend.port,
                                        st.system_proxy.state
                                    ),
                                    Locale::EnUs => format!(
                                        "Phase: {:?} · Gateway :{} · Frontend :{} · Proxy: {:?}",
                                        st.phase,
                                        st.gateway.port,
                                        st.frontend.port,
                                        st.system_proxy.state
                                    ),
                                },
                                None => tr(locale, "Disconnected", "未连接")
                                    .to_owned(),
                            },
                            palette,
                        ))
                        .child(flat_info_row(
                            tr(locale, "Preferences TOML", "TOML 配置文件"),
                            &config_path_str,
                            palette,
                        ))
                        .child(flat_info_row(
                            tr(locale, "Local SQLite WAL", "本地 SQLite WAL"),
                            db_label,
                            palette,
                        )),
                    palette,
                ))
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Show Developer Panel controls",
                        "显示开发者面板入口",
                    ),
                    tr(
                        locale,
                        "Show the component preview, mock transport, and debugging tools in the Workspace sidebar.",
                        "在工作区右栏显示组件预览、模拟传输和其他调试工具。",
                    ),
                    "set-view-devtools",
                    cfg.show_developer_tools,
                    palette,
                    move |v, cx| {
                        st_dev_tools.update(cx, |s, cx| {
                            s.store.set_show_developer_tools(v);
                            cx.notify();
                        });
                    },
                ))
                .child({
                    let st_reset = app_state.clone();
                    h_flex()
                        .py_3p5()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "TOML Preferences",
                                    "TOML 偏好配置",
                                )),
                        )
                        .child(
                            action_button(
                                "set-reset-config-btn",
                                t(locale, UiText::SettingsResetConfig),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_reset.update(cx, |s, cx| {
                                        s.store.delete_confirm_modal =
                                            Some(DeleteConfirmTarget::ResetConfig);
                                        cx.notify();
                                    });
                                }),
                        )
                }),
        )
        .into_any_element()

}
