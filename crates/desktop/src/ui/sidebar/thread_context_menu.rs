use crate::theme::DesktopPalette;
use crate::ui::thread_confirmation::{ThreadAction, confirm_thread_action, request_thread_action};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::{App, ClipboardItem, Entity, Pixels, Point, Window};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, ThreadCopyTargets};
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};

fn append_copy_items(
    builder: ContextMenuBuilder,
    app_state: &Entity<AppState>,
    targets: ThreadCopyTargets,
    locale: Locale,
) -> ContextMenuBuilder {
    let project_path = targets.project_path.clone();
    let project_disabled = project_path.is_none();
    let session_path = targets.session_path.display().to_string();
    let log_path = targets.log_path.display().to_string();
    let trace_path = targets.trace_path.display().to_string();
    let session_id = targets.session_id.clone();

    let _ = app_state;

    builder
        .item_full(
            "thread-copy-project-path",
            tr(locale, "Project path", "项目路径"),
            Some(LucideIcon::Folder),
            None,
            ContextMenuTone::Default,
            project_disabled,
            false,
            move |_, cx| {
                let Some(ref path) = project_path else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
            },
        )
        .item(
            "thread-copy-session-path",
            tr(locale, "Session path", "会话路径"),
            Some(LucideIcon::FolderOpen),
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(session_path.clone()));
            },
        )
        .item(
            "thread-copy-log-path",
            tr(locale, "Log path", "日志路径"),
            Some(LucideIcon::FileText),
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(log_path.clone()));
            },
        )
        .item(
            "thread-copy-session-id",
            tr(locale, "Session ID", "会话 ID"),
            Some(LucideIcon::Hash),
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(session_id.clone()));
            },
        )
        .separator()
        .item(
            "thread-copy-trace-path",
            tr(locale, "Call trace path", "轨迹路径"),
            Some(LucideIcon::Activity),
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(trace_path.clone()));
            },
        )
}

/// Opens the standalone copy-target context menu (used by the hover `···` row popover).
pub(super) fn open_thread_copy_menu(
    app_state: &Entity<AppState>,
    thread_id: &str,
    position: Point<Pixels>,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) {
    let targets = app_state.read(cx).store.thread_copy_targets(thread_id);
    let menu = append_copy_items(
        ContextMenuBuilder::new(format!("thread-copy-{thread_id}")),
        app_state,
        targets,
        locale,
    );
    open_context_menu(app_state, position, menu, window, cx);
}

fn append_move_project_items(
    mut builder: ContextMenuBuilder,
    app_state: &Entity<AppState>,
    thread_id: String,
    current_project_id: String,
    user_projects: Vec<(String, String, bool)>,
    locale: Locale,
) -> ContextMenuBuilder {
    for (pid, pname, is_remote) in user_projects {
        let is_current = pid == current_project_id;
        let st_p = app_state.clone();
        let tid_p = thread_id.clone();
        let pid_click = pid.clone();
        let icon = if is_remote {
            Some(LucideIcon::Globe)
        } else {
            Some(LucideIcon::Folder)
        };
        builder = builder.item_full(
            format!("thread-move-to-{pid}"),
            pname,
            icon,
            None,
            ContextMenuTone::Default,
            is_current,
            is_current,
            move |_, cx| {
                let t = tid_p.clone();
                let p = pid_click.clone();
                st_p.update(cx, |s, cx| {
                    s.move_thread_to_project_live(&t, &p, cx);
                });
            },
        );
    }
    let is_no_proj = current_project_id == crate::domain::NO_PROJECT_ID;
    let st_none = app_state.clone();
    let tid_none = thread_id;
    builder.separator().item_full(
        "thread-move-to-no-project",
        tr(locale, "No project", "普通对话（无项目）"),
        Some(LucideIcon::MessageCircle),
        None,
        ContextMenuTone::Default,
        is_no_proj,
        is_no_proj,
        move |_, cx| {
            let t = tid_none.clone();
            st_none.update(cx, |s, cx| {
                s.move_thread_to_project_live(&t, crate::domain::NO_PROJECT_ID, cx);
            });
        },
    )
}

/// Opens the standalone move-to-project context menu (used by the hover `···` row popover).
pub(super) fn open_thread_move_project_menu(
    app_state: &Entity<AppState>,
    thread_id: &str,
    position: Point<Pixels>,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) {
    let (current_project_id, user_projects) = {
        let store = &app_state.read(cx).store;
        let cur_pid = store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.project_id.clone())
            .unwrap_or_else(|| crate::domain::NO_PROJECT_ID.to_owned());
        let projs: Vec<(String, String, bool)> = store
            .user_projects()
            .map(|p| (p.id.clone(), p.name.clone(), p.is_remote()))
            .collect();
        (cur_pid, projs)
    };
    let menu = append_move_project_items(
        ContextMenuBuilder::new(format!("thread-move-{thread_id}")),
        app_state,
        thread_id.to_owned(),
        current_project_id,
        user_projects,
        locale,
    );
    open_context_menu(app_state, position, menu, window, cx);
}

/// Builds the full sidebar thread right-click context menu with Call Trace & cascading Copy submenu.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_thread_context_menu(
    app_state: &Entity<AppState>,
    thread_id: String,
    prefix: String,
    is_working: bool,
    is_pinned: bool,
    is_archived: bool,
    has_completed_turns: bool,
    session_mod_overrides: usize,
    timeline_scroll_y: f32,
    locale: Locale,
    palette: DesktopPalette,
    cx: &App,
) -> ContextMenuBuilder {
    let (targets, current_project_id, user_projects) = {
        let store = &app_state.read(cx).store;
        let targets = store.thread_copy_targets(&thread_id);
        let cur_pid = store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.project_id.clone())
            .unwrap_or_else(|| crate::domain::NO_PROJECT_ID.to_owned());
        let projs: Vec<(String, String, bool)> = store
            .user_projects()
            .map(|p| (p.id.clone(), p.name.clone(), p.is_remote()))
            .collect();
        (targets, cur_pid, projs)
    };
    let can_move_project = !is_working
        && (!user_projects.is_empty() || current_project_id != crate::domain::NO_PROJECT_ID);
    let st_open = app_state.clone();
    let st_rename = app_state.clone();
    let st_retitle = app_state.clone();
    let st_move = app_state.clone();
    let st_mods = app_state.clone();
    let st_trace = app_state.clone();
    let st_stop = app_state.clone();
    let st_pin = app_state.clone();
    let st_arch = app_state.clone();
    let st_copy = app_state.clone();
    let st_del = app_state.clone();

    let id_open = thread_id.clone();
    let id_rename = thread_id.clone();
    let id_retitle = thread_id.clone();
    let id_move = thread_id.clone();
    let id_mods = thread_id.clone();
    let id_trace = thread_id.clone();
    let id_stop = thread_id.clone();
    let id_pin = thread_id.clone();
    let id_arch = thread_id.clone();
    let id_del = thread_id;

    let mods_label = match (locale, session_mod_overrides) {
        (Locale::ZhCn, 0) => "模块配置…".to_owned(),
        (Locale::ZhCn, n) => format!("模块配置 ({n})…"),
        (Locale::EnUs, 0) => "Modules…".to_owned(),
        (Locale::EnUs, n) => format!("Modules ({n})…"),
    };

    ContextMenuBuilder::new(format!("thread-row-{id_open}"))
        .item(
            "thread-open",
            tr(locale, "Open", "打开"),
            Some(LucideIcon::MessageSquare),
            move |_, cx| {
                let id = id_open.clone();
                st_open.update(cx, |s, cx| {
                    s.store.select_thread(&id);
                    if s.store.right_dock_open
                        || s.store.remote_ssh_target_for_thread(&id).is_some()
                    {
                        s.refresh_live_git_diff(cx);
                    }
                    cx.notify();
                });
            },
        )
        .item(
            "thread-rename",
            tr(locale, "Rename", "重命名"),
            Some(LucideIcon::Pencil),
            move |_, cx| {
                let id = id_rename.clone();
                let pref = prefix.clone();
                st_rename.update(cx, |s, cx| {
                    s.store.start_renaming_thread(
                        &id,
                        crate::state::ThreadRenameSurface::Sidebar { prefix: pref },
                    );
                    cx.notify();
                });
            },
        )
        .when(has_completed_turns && !is_archived, |m| {
            m.item(
                "thread-retitle",
                tr(locale, "Regenerate title", "重新生成标题"),
                Some(LucideIcon::RefreshCw),
                move |_, cx| {
                    let id = id_retitle.clone();
                    st_retitle.update(cx, |s, cx| {
                        s.schedule_auto_thread_title(&id, true, cx);
                        cx.notify();
                    });
                },
            )
        })
        .when(can_move_project, |m| {
            m.submenu(
                "thread-move-project",
                tr(locale, "Move to project", "移至项目"),
                Some(LucideIcon::Folder),
                move |sub| {
                    append_move_project_items(
                        sub,
                        &st_move,
                        id_move,
                        current_project_id,
                        user_projects,
                        locale,
                    )
                },
            )
        })
        .item(
            "thread-modules",
            mods_label,
            Some(LucideIcon::Blocks),
            move |_, cx| {
                let id = id_mods.clone();
                st_mods.update(cx, |s, cx| {
                    s.store.open_modules_popup_for_session(id);
                    cx.notify();
                });
            },
        )
        .item(
            "thread-trace",
            tr(locale, "View call trace", "查看调用轨迹"),
            Some(LucideIcon::Activity),
            move |_, cx| {
                let id = id_trace.clone();
                st_trace.update(cx, |s, cx| {
                    s.open_call_trace_live(id, Some(timeline_scroll_y), cx);
                });
            },
        )
        .when(is_working, |m| {
            m.item(
                "thread-stop",
                tr(locale, "Stop", "停止"),
                Some(LucideIcon::Pause),
                move |_, cx| {
                    let id = id_stop.clone();
                    st_stop.update(cx, |s, cx| {
                        s.store.stop_thread(&id);
                        cx.notify();
                    });
                },
            )
        })
        .when(!is_archived, |m| {
            m.item(
                "thread-pin",
                if is_pinned {
                    tr(locale, "Unpin", "取消置顶")
                } else {
                    tr(locale, "Pin", "置顶")
                },
                Some(LucideIcon::Pin),
                move |_, cx| {
                    let id = id_pin.clone();
                    st_pin.update(cx, |s, cx| {
                        s.store.toggle_pin_thread(&id);
                        cx.notify();
                    });
                },
            )
        })
        .submenu(
            "thread-copy",
            tr(locale, "Copy", "复制"),
            Some(LucideIcon::Copy),
            move |sub| append_copy_items(sub, &st_copy, targets, locale),
        )
        .separator()
        .item(
            "thread-archive",
            if is_archived {
                tr(locale, "Unarchive", "取消归档")
            } else {
                tr(locale, "Archive", "归档")
            },
            Some(if is_archived {
                LucideIcon::ArchiveRestore
            } else {
                LucideIcon::Archive
            }),
            move |window, cx| {
                if is_archived {
                    st_arch.update(cx, |s, cx| {
                        s.store.unarchive_thread(&id_arch);
                        cx.notify();
                    });
                } else {
                    request_thread_action(
                        &st_arch,
                        &id_arch,
                        ThreadAction::Archive,
                        palette,
                        window,
                        cx,
                    );
                }
            },
        )
        .danger_item(
            "thread-delete",
            tr(locale, "Delete", "删除"),
            Some(LucideIcon::Trash),
            move |window, cx| {
                request_thread_action(&st_del, &id_del, ThreadAction::Delete, palette, window, cx);
            },
        )
}

/// Batch actions always operate on the exact visible range. Never archive a subset
/// of a selection that also contains already-archived rows.
pub(super) fn build_batch_thread_menu(
    app_state: &Entity<AppState>,
    targets: Vec<String>,
    locale: Locale,
    palette: DesktopPalette,
    cx: &App,
) -> ContextMenuBuilder {
    let threads = &app_state.read(cx).store.threads;
    let can_archive = targets.iter().all(|id| {
        threads
            .iter()
            .any(|thread| thread.id == *id && !thread.archived)
    });
    let count = targets.len();
    let archive_state = app_state.clone();
    let delete_state = app_state.clone();
    let archive_targets = targets.clone();
    ContextMenuBuilder::new("thread-batch")
        .when(can_archive, |menu| {
            menu.item(
                "thread-batch-archive",
                ThreadAction::Archive.label(locale, count),
                Some(LucideIcon::Archive),
                move |window, cx| {
                    confirm_thread_action(
                        &archive_state,
                        archive_targets.clone(),
                        ThreadAction::Archive,
                        palette,
                        window,
                        cx,
                    )
                },
            )
        })
        .danger_item(
            "thread-batch-delete",
            ThreadAction::Delete.label(locale, count),
            Some(LucideIcon::Trash),
            move |window, cx| {
                confirm_thread_action(
                    &delete_state,
                    targets.clone(),
                    ThreadAction::Delete,
                    palette,
                    window,
                    cx,
                )
            },
        )
}
