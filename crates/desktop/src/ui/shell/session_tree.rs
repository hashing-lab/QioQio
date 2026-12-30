use super::*;

pub(super) fn render_session_tree_panel(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let events = store.active_thread_session_events();
    let focused_event_id = store.focused_event_id.clone();
    let bb_snap = store.active_blackboard_snapshot();
    let bb_total = bb_snap.entries.len() + bb_snap.intents.len();
    let frontier_progress = store.active_local_session_status().and_then(|status| {
        (status.frontier_total > 0)
            .then(|| format!("{}/{}", status.frontier_covered, status.frontier_total))
    });
    let is_worktree = store
        .active_thread()
        .is_some_and(|t| t.workspace_strategy.is_worktree());
    let thread_title = store
        .active_thread()
        .map(|t| t.title.clone())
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
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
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
                            .tooltip(tr(
                                locale,
                                "Refresh session events and blackboard",
                                "刷新会话事件与黑板",
                            ))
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
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(format!("{strategy_label} · {workdir_label}")),
                )
                .child(
                    div()
                        .text_size(palette.fs(10.5))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(match locale {
                            Locale::EnUs => format!("Session: {session_dir_label}"),
                            Locale::ZhCn => format!("会话目录：{session_dir_label}"),
                        }),
                )
                .when(is_worktree, |col| {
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
                                .on_click(move |_, _, cx| {
                                    st_wt_clean.update(cx, |s, cx| {
                                        s.remove_active_worktree_live(cx);
                                    });
                                }),
                            ),
                    )
                }),
        )
        // Event Tree (events.jsonl) with Rewind
        .child(
            v_flex()
                .gap_1p5()
                .pb_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => format!("Event Tree ({})", events.len()),
                                    Locale::ZhCn => format!("事件树 ({})", events.len()),
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child("events.jsonl"),
                        ),
                )
                .when(events.is_empty(), |col| {
                    col.child(
                        div()
                            .py_2()
                            .text_size(palette.fs(11.5))
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No persisted Harness events yet. Send a turn in this thread to populate the event tree and enable Rewind.",
                                "暂无已持久化的 Harness 事件。发送一轮对话后即可生成事件树并支持回溯。",
                            )),
                    )
                })
                .children(events.into_iter().rev().take(24).map(|ev| {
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
                        .rounded_md()
                        .bg(if is_focused {
                            palette.accent_soft
                        } else {
                            palette.bg_surface
                        })
                        .border_1()
                        .border_color(if is_focused || is_head {
                            palette.border_focus
                        } else {
                            palette.border_subtle
                        })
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
                                                .px_1p5()
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(palette.bg_surface_elevated)
                                                .text_size(palette.fs(10.0))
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
                                                    .bg(palette.accent)
                                                    .text_size(palette.fs(9.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.on_accent)
                                                    .child("HEAD"),
                                            )
                                        })
                                        .when(is_focused, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.purple_soft)
                                                    .text_size(palette.fs(9.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.purple)
                                                    .child(tr(locale, "Evidence", "证据定位")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(palette.fs(10.0))
                                                .text_color(palette.text_muted)
                                                .child(short_id),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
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
                            .on_click(move |_, _, cx| {
                                let target = eid.clone();
                                st_rw.update(cx, |s, cx| {
                                    s.rewind_active_thread_live(&target, cx);
                                });
                            }),
                        )
                })),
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
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            Icon::new(LucideIcon::Database)
                                .size(palette.icon(13.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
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

