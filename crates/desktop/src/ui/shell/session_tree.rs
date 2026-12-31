use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::{Disableable as _, WindowExt as _};

use super::*;

pub(super) fn render_session_tree_panel(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let events = store.active_thread_session_events();
    let total_events = events.len();
    let focused_event_id = store.focused_event_id.clone();
    let mut visible_events: Vec<_> = events.iter().rev().take(24).cloned().collect();
    if let Some(ref fid) = focused_event_id
        && !visible_events.iter().any(|ev| ev.event_id == *fid)
        && let Some(focused_ev) = events.iter().find(|ev| ev.event_id == *fid)
    {
        visible_events.push(focused_ev.clone());
    }
    let hidden_events = total_events.saturating_sub(visible_events.len());
    let bb_snap = store.active_blackboard_snapshot();
    let bb_total = bb_snap.entries.len() + bb_snap.intents.len();
    let frontier_progress = store.active_local_session_status().and_then(|status| {
        (status.frontier_total > 0)
            .then(|| format!("{}/{}", status.frontier_covered, status.frontier_total))
    });
    let worktree_info = store.active_thread().and_then(|t| match &t.workspace_strategy {
        crate::domain::WorkspaceStrategy::Worktree { branch, path } => {
            Some((branch.clone(), path.clone()))
        }
        crate::domain::WorkspaceStrategy::Local => None,
    });
    let thread_title = store
        .active_thread()
        .map(|t| t.display_title(locale).to_owned())
        .unwrap_or_else(|| tr(locale, "No active thread", "暂无活动对话").to_owned());
    let remote_target = store.active_remote_ssh_target();
    let strategy_label = if remote_target.is_some() {
        tr(locale, "Remote SSH", "远程 SSH").to_owned()
    } else {
        store
            .active_thread()
            .map(|t| t.workspace_strategy.short_badge_for(locale))
            .unwrap_or_else(|| tr(locale, "Local", "本地").to_owned())
    };
    let workdir_label = if let Some((ref host, ref remote_path)) = remote_target {
        format!("{host}:{remote_path}")
    } else {
        store
            .active_workdir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tr(locale, "No local project attached", "未关联本地项目").to_owned())
    };
    let session_dir_label = if let Some((ref host, _)) = remote_target {
        store
            .active_thread_id
            .as_deref()
            .and_then(|tid| store.remote_session_info.get(tid))
            .map(|info| format!("{host}:{}", info.session_dir.as_str()))
            .unwrap_or_else(|| {
                let tid = store.active_thread_id.as_deref().unwrap_or("session");
                format!("{host}:desktop-remote/sessions/{tid}")
            })
    } else {
        store
            .active_thread_session_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "—".to_owned())
    };
    let st_refresh = app_state.clone();
    let st_wt_merge = app_state.clone();
    let st_wt_clean = app_state.clone();
    let st_open_bb = app_state.clone();
    let refresh_tip = tr(
        locale,
        "Refresh session events and blackboard",
        "刷新会话事件与黑板",
    );

    v_flex()
        .size_full()
        .min_h_0()
        .overflow_y_scrollbar()
        .id("dock-session-tree-scroll")
        .p_3p5()
        .gap_4()
        // Active thread & worktree context summary
        .child(
            v_flex()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(thread_title),
                        )
                        .child(
                            icon_button(
                                "tree-panel-refresh",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(refresh_tip)
                            .tooltip(refresh_tip)
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.refresh_local_blackboard(cx);
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(format!("{strategy_label} · {workdir_label}")),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(match locale {
                            Locale::EnUs => format!("Session: {session_dir_label}"),
                            Locale::ZhCn => format!("会话目录：{session_dir_label}"),
                        }),
                )
                .when_some(worktree_info, |col, (wt_branch, wt_path)| {
                    let pal_dlg = *palette;
                    col.child(
                        h_flex()
                            .pt_1p5()
                            .gap_1p5()
                            .child(
                                action_button(
                                    "tree-wt-merge",
                                    tr(locale, "Merge → Base", "合并到基线"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_wt_merge.update(cx, |s, cx| {
                                        s.merge_active_worktree_live(cx);
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "tree-wt-clean",
                                    tr(locale, "Clean Worktree", "清理 Worktree"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, window, cx| {
                                    if window.has_active_dialog(cx) {
                                        return;
                                    }
                                    let wt_name = wt_branch.clone();
                                    let wt_path_display = wt_path.clone();
                                    let st_confirm = st_wt_clean.clone();
                                    window.open_alert_dialog(cx, move |dialog, _, cx| {
                                        let locale = st_confirm.read(cx).store.active_locale();
                                        let title = match locale {
                                            Locale::EnUs => {
                                                format!("Clean Worktree \"{wt_name}\"?")
                                            }
                                            Locale::ZhCn => format!("清理 Worktree「{wt_name}」？"),
                                        };
                                        let detail = match locale {
                                            Locale::EnUs => format!(
                                                "Removes the isolated Worktree ({wt_path_display}) and returns this conversation to the local workspace. Uncommitted changes inside the Worktree will be lost."
                                            ),
                                            Locale::ZhCn => format!(
                                                "将删除隔离的 Worktree 目录（{wt_path_display}）并将当前对话切回本地工作区，Worktree 内未提交的变更将丢失。"
                                            ),
                                        };
                                        let st_run = st_confirm.clone();
                                        dialog
                                            .title(title)
                                            .entrance(DialogEntrance::None)
                                            .centered()
                                            .on_ok(|_, _, _| false)
                                            .child(
                                                div()
                                                    .id("worktree-clean-dialog")
                                                    .text_size(pal_dlg.fonts.sm)
                                                    .text_color(pal_dlg.text_secondary)
                                                    .child(detail)
                                                    .test_support(),
                                            )
                                            .footer(
                                                h_flex()
                                                    .w_full()
                                                    .justify_end()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "worktree-clean-cancel",
                                                            tr(locale, "Cancel", "取消"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Default,
                                                            &pal_dlg,
                                                        )
                                                        .on_click(|_, window, cx| {
                                                            window.close_dialog(cx);
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "worktree-clean-confirm",
                                                            tr(
                                                                locale,
                                                                "Clean Worktree",
                                                                "清理 Worktree",
                                                            ),
                                                            ControlTone::Danger,
                                                            ControlSize::Default,
                                                            &pal_dlg,
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            st_run.update(cx, |s, cx| {
                                                                s.remove_active_worktree_live(cx);
                                                            });
                                                            window.close_dialog(cx);
                                                        }),
                                                    ),
                                            )
                                    });
                                }),
                            ),
                    )
                }),
        )
        // Event Tree (events.jsonl) with Rewind
        .child(
            v_flex()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => format!("Event tree ({total_events})"),
                                    Locale::ZhCn => format!("事件树 ({total_events})"),
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_family(palette.mono_font_family)
                                .text_color(palette.text_muted)
                                .child("events.jsonl"),
                        ),
                )
                .when(visible_events.is_empty(), |col| {
                    col.child(
                        div()
                            .py_2()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No persisted Harness events yet. Send a turn in this conversation to populate the event tree and enable Rewind.",
                                "暂无已持久化的 Harness 事件。发送一轮对话后即可生成事件树并支持回溯。",
                            )),
                    )
                })
                .children(visible_events.into_iter().map(|ev| {
                    let eid = ev.event_id.clone();
                    let short_id: String = ev.event_id.chars().take(8).collect();
                    let indent_px = (ev.depth.min(4) as f32) * 10.0;
                    let is_head = ev.is_head;
                    let is_focused = focused_event_id.as_deref() == Some(ev.event_id.as_str());
                    let st_rw = app_state.clone();
                    h_flex()
                        .id(ElementId::Name(format!("dock-ev-card-{}", ev.event_id).into()))
                        .test_support()
                        .ml(px(indent_px))
                        .py_1p5()
                        .px_2()
                        .rounded(palette.controls.radius_sm)
                        .bg(if is_focused {
                            palette.accent_soft
                        } else if is_head {
                            palette.bg_row_active.opacity(0.6)
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .border_b_1()
                        .border_color(palette.border_subtle.opacity(0.55))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.accent)
                                                .child(ev.kind),
                                        )
                                        .when(is_head, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.accent_soft)
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.accent)
                                                    .child(tr(locale, "Current", "当前")),
                                            )
                                        })
                                        .when(is_focused, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.purple_soft)
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.purple)
                                                    .child(tr(locale, "Evidence", "证据定位")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(short_id),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(ev.preview),
                                ),
                        )
                        .child(
                            action_button(
                                ElementId::Name(format!("dock-ev-rw-{}", ev.event_id).into()),
                                if is_head {
                                    tr(locale, "Active", "当前")
                                } else {
                                    tr(locale, "Rewind", "回溯")
                                },
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(is_head)
                            .on_click(move |_, _, cx| {
                                let target = eid.clone();
                                st_rw.update(cx, |s, cx| {
                                    s.rewind_active_thread_live(&target, cx);
                                });
                            }),
                        )
                }))
                .when(hidden_events > 0, |col| {
                    col.child(
                        div()
                            .id("dock-ev-overflow-note")
                            .pt_1()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(match locale {
                                Locale::EnUs => {
                                    format!("+{hidden_events} earlier events in events.jsonl")
                                }
                                Locale::ZhCn => {
                                    format!("events.jsonl 中另有 {hidden_events} 条更早事件")
                                }
                            })
                            .test_support(),
                    )
                }),
        )
        // Quick jump footer to dedicated Blackboard panel
        .child(
            h_flex()
                .id("tree-jump-blackboard")
                .test_support()
                .cursor_pointer()
                .w_full()
                .p_2p5()
                .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                .justify_between()
                .items_center()
                .gap_2()
                .hover(|s| s.bg(palette.bg_row_hover))
                .on_click(move |_, _, cx| {
                    st_open_bb.update(cx, |s, cx| {
                        s.store.open_blackboard_panel();
                        s.refresh_local_blackboard(cx);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Database)
                                .size(palette.icon(13.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(match (locale, frontier_progress.as_deref()) {
                                    (Locale::EnUs, Some(p)) => {
                                        format!("Shared Blackboard ({bb_total}) · Frontier {p}")
                                    }
                                    (Locale::ZhCn, Some(p)) => {
                                        format!("共享黑板 ({bb_total}) · 覆盖 {p}")
                                    }
                                    (Locale::EnUs, None) => format!("Shared Blackboard ({bb_total})"),
                                    (Locale::ZhCn, None) => format!("共享黑板 ({bb_total})"),
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.accent)
                                .child(tr(locale, "Open panel", "打开面板")),
                        )
                        .child(
                            Icon::new(LucideIcon::ArrowRight)
                                .size(palette.icon(11.5))
                                .text_color(palette.accent),
                        ),
                ),
        )
}

