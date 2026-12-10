use super::*;

pub(super) fn render_session_tree_panel(
    app_state: &Entity<AppState>,
    blackboard_note_input: &Entity<InputState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let events = store.active_thread_session_events();
    let bb_entries = store.active_blackboard_entries();
    let frontier = store.active_local_session_status().and_then(|status| {
        (status.frontier_total > 0).then(|| format!("{}/{}", status.frontier_covered, status.frontier_total))
    });
    let is_worktree = store
        .active_thread()
        .is_some_and(|t| t.workspace_strategy.is_worktree());
    let thread_title = store
        .active_thread()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tr(locale, "No active thread", "暂无活动对话").to_owned());
    let strategy_label = store
        .active_thread()
        .map(|t| t.workspace_strategy.short_badge_for(locale))
        .unwrap_or_else(|| tr(locale, "Local", "本地").to_owned());
    let workdir_label = store
        .active_workdir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| tr(locale, "No local project attached", "未关联本地项目").to_owned());
    let session_dir_label = store
        .active_thread_session_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "—".to_owned());
    let st_refresh = app_state.clone();
    let st_wt_merge = app_state.clone();
    let st_wt_clean = app_state.clone();
    let st_bb_add = app_state.clone();
    let bb_in = blackboard_note_input.clone();
    let bb_in_submit = blackboard_note_input.clone();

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
                    let st_rw = app_state.clone();
                    h_flex()
                        .ml(px(indent_px))
                        .py_1p5()
                        .px_2()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if is_head {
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
                                                    .text_color(gpui_kit::rgb(0xffffff))
                                                    .child("HEAD"),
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
                                    s.store.rewind_active_thread_to_event(&target);
                                    cx.notify();
                                });
                            }),
                        )
                })),
        )
        // Shared BlackboardStore entries
        .child(
            v_flex()
                .gap_1p5()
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
                                    Locale::EnUs => format!("Blackboard ({})", bb_entries.len()),
                                    Locale::ZhCn => format!("共享黑板 ({})", bb_entries.len()),
                                }),
                        )
                        .when_some(frontier, |row, progress| row.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(format!("{} {progress}", tr(locale, "Frontier", "覆盖进度"))),
                        )),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(
                            crate::ui::context_menu::with_input_edit_context_menu(
                                Input::new(&bb_in).small(),
                                &bb_in,
                                app_state,
                            ),
                        ))
                        .child(
                            action_button(
                                "dock-bb-add",
                                tr(locale, "Add", "添加"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                let raw = bb_in_submit.read(cx).value().to_string();
                                if raw.trim().is_empty() {
                                    return;
                                }
                                if st_bb_add.update(cx, |s, cx| s.add_local_blackboard_note(&raw, cx)) {
                                    bb_in_submit.update(cx, |i, cx| i.set_value("", window, cx));
                                }
                            }),
                        ),
                )
                .when(bb_entries.is_empty(), |col| {
                    col.child(
                        div()
                            .py_2()
                            .text_size(palette.fs(11.5))
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "The session blackboard is empty.",
                                "当前会话黑板暂无记录。",
                            )),
                    )
                })
                .children(bb_entries.into_iter().take(24).map(|entry| {
                    let state = match entry.kind {
                        Some(qioqio_core::BlackboardEntryKind::Fact) => tr(locale, "Fact", "事实"),
                        Some(qioqio_core::BlackboardEntryKind::Finding) => tr(locale, "Finding", "发现"),
                        _ => "",
                    };
                    let metadata = if state.is_empty() {
                        format!("{} · {}", entry.owner, entry.status)
                    } else {
                        format!("{state} · {} · {}", entry.owner, entry.status)
                    };
                    v_flex()
                        .py_1p5()
                        .px_2()
                        .gap_0p5()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(entry.key),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .child(metadata),
                                ),
                        )
                        .when(!entry.preview.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_size(palette.fs(11.0))
                                    .text_color(palette.text_secondary)
                                    .truncate()
                                    .child(entry.preview),
                            )
                        })
                })),
        )
}

