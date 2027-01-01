use super::*;

pub(super) fn render_agent_switch_modal(
    app_state: &Entity<AppState>,
    pending: &PendingAgentSwitch,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let st_backdrop = app_state.clone();
    let st_cancel = app_state.clone();
    let st_close_x = app_state.clone();
    let st_collab = app_state.clone();
    let st_confirm = app_state.clone();

    let from_name = pending.from_backend.display_name();
    let to_name = pending.to_backend.display_name();

    let preview_lines: String = pending
        .preview_summary
        .lines()
        .take(7)
        .collect::<Vec<_>>()
        .join("\n");

    let info_row = |icon: LucideIcon, lead: &'static str, body: String| {
        h_flex()
            .items_start()
            .gap_2p5()
            .child(
                div().pt(px(2.0)).flex_shrink_0().child(
                    Icon::new(icon)
                        .size(palette.icon(14.5))
                        .text_color(palette.accent),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.5))
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(lead),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(body),
                    ),
            )
    };

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("agent-switch-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.cancel_agent_backend_switch();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            crate::ui::controls::style_dialog_panel(
                v_flex()
                    .id("agent-switch-dialog")
                    .w(px(556.0))
                    .max_w(px(600.0))
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation()),
                palette,
            )
                // Header with calm inline Agent A -> Agent B transition
                .child(
                    h_flex()
                        .px_5()
                        .pt_4()
                        .pb_3()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(render_agent_runtime_icon(
                                                    pending.from_backend,
                                                    palette.icon(13.5),
                                                    palette,
                                                ))
                                                .child(
                                                    crate::ui::controls::inline_label(
                                                        from_name,
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_secondary),
                                                ),
                                        )
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.text_muted),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(render_agent_runtime_icon(
                                                    pending.to_backend,
                                                    palette.icon(13.5),
                                                    palette,
                                                ))
                                                .child(
                                                    crate::ui::controls::inline_label(
                                                        to_name,
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.lg)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(match locale {
                                            Locale::EnUs => format!("Start a new {to_name} session?"),
                                            Locale::ZhCn => format!("要开启新的 {to_name} 对话吗？"),
                                        }),
                                ),
                        )
                        .child(
                            icon_button(
                                "agent-switch-close-x",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(tr(locale, "Close", "关闭"))
                            .tooltip(tr(locale, "Close (Esc)", "关闭 (Esc)"))
                            .on_click(move |_, _, cx| {
                                st_close_x.update(cx, |s, cx| {
                                    s.store.cancel_agent_backend_switch();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Body: honest explanation + compressed handoff preview
                .child(
                    v_flex()
                        .px_5()
                        .py_4()
                        .gap_3()
                        .child(info_row(
                            LucideIcon::Lock,
                            tr(
                                locale,
                                "Single-agent session boundary",
                                "单 Agent 对话隔离边界",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "An active session cannot switch from {from_name} to {to_name} mid-thread because each agent maintains its own runtime state and tool context."
                                ),
                                Locale::ZhCn => format!(
                                    "由于每个 Agent 都维护独立的运行时状态和工具上下文，进行中的对话无法直接从 {from_name} 中途切换为 {to_name}。"
                                ),
                            },
                        ))
                        .child(info_row(
                            LucideIcon::ArrowRightLeft,
                            tr(
                                locale,
                                "Compress and hand off to new session",
                                "自动压缩并交接至新对话",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "Confirming creates a brand-new {to_name} session in this workspace, automatically compresses the current conversation ({} messages / {} turns) into a structured summary, and sends it to the new session immediately.",
                                    pending.message_count, pending.turn_count
                                ),
                                Locale::ZhCn => format!(
                                    "确认后将在当前工作区新建 {to_name} 对话，自动把当前对话（{} 条消息 / {} 轮）压缩为结构化摘要并立即发送给新对话。",
                                    pending.message_count, pending.turn_count
                                ),
                            },
                        ))
                        .child(info_row(
                            LucideIcon::GitBranch,
                            tr(
                                locale,
                                "Original session preserved",
                                "原对话将完整保留",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "Your existing {from_name} thread (“{}”) remains untouched in the sidebar so you can revisit it anytime.",
                                    pending.source_title
                                ),
                                Locale::ZhCn => format!(
                                    "你原有的 {from_name} 对话（“{}”）会完好保留在侧边栏中，随时可切回查看。",
                                    pending.source_title
                                ),
                            },
                        ))
                        .child(
                            crate::ui::controls::style_flat_section(
                                v_flex().mt_1().pt_3().gap_1(),
                                palette,
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Handoff summary preview",
                                        "压缩交接内容预览",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .max_h(px(110.0))
                                    .overflow_hidden()
                                    .child(preview_lines),
                            ),
                        ),
                )
                // Footer actions
                .child(
                    h_flex()
                        .flex_wrap()
                        .px_5()
                        .py_3()
                        .gap_2()
                        .items_center()
                        .justify_end()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            action_button(
                                "agent-switch-cancel",
                                t(locale, UiText::ProvidersCancel),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.cancel_agent_backend_switch();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "agent-switch-collaborate",
                                tr(locale, "Collaborate in this thread", "拉入当前对话协同"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Users))
                            .on_click(move |_, _, cx| {
                                st_collab.update(cx, |s, cx| {
                                    s.collaborate_pending_agent_switch(cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "agent-switch-confirm",
                                match locale {
                                    Locale::EnUs => format!("Compress & start {to_name} session"),
                                    Locale::ZhCn => format!("压缩并开启 {to_name} 对话"),
                                },
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::ArrowRightLeft))
                            .on_click(move |_, _, cx| {
                                st_confirm.update(cx, |s, cx| {
                                    s.confirm_agent_switch_handoff(cx);
                                });
                            }),
                        ),
                )
                .test_support(),
            "anim-agent-switch-dialog",
        ))
        .test_support()
}

pub(super) fn set_textarea_and_focus_end(
    inp: &mut TextareaState,
    text: String,
    window: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    let line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(text, window, cx);
    inp.set_cursor_position(gpui_kit::base::input::Position::new(line, col), window, cx);
    inp.focus(window, cx);
}

/// Centered "Confirm Undo" dialog shown before rewinding a conversation turn.
/// Mirrors the clean card design (`Only the conversation will be rewound; your files will be
/// left as-is.`, optional `Revert file changes` checkbox + changed files list, `Cancel` /
/// `Confirm ↵`).
pub(super) fn render_undo_confirm_modal(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    pending: &PendingUndoConfirm,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let revert_files = pending.revert_files;
    let has_file_revert =
        pending.checkpoint_git_ref.is_some() && !pending.changed_files.is_empty();
    let changed_files = pending.changed_files.clone();
    let attachment_count = pending.attachment_count;
    let has_acp_context = pending.has_acp_context;
    let has_worktrees_in_range = pending.has_worktrees_in_range;

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_checkbox = app_state.clone();
    let st_confirm = app_state.clone();
    let inp_confirm = composer_input.clone();

    let title_text = if locale == Locale::ZhCn {
        "确认撤回"
    } else {
        "Confirm undo"
    };
    let desc_text = match (locale, revert_files) {
        (Locale::ZhCn, false) => "仅撤回对话记录，工作区文件将保持不变。",
        (Locale::ZhCn, true) => "将同时撤回对话记录，并还原此节点之后的文件变更。",
        (Locale::EnUs, false) => "Only the conversation will be rewound; your files will be left as-is.",
        (Locale::EnUs, true) => "Both the conversation and file changes since this point will be reverted.",
    };
    let checkbox_label = if locale == Locale::ZhCn {
        "同时还原文件变更"
    } else {
        "Revert file changes"
    };
    let cancel_label = if locale == Locale::ZhCn {
        "取消"
    } else {
        "Cancel"
    };
    let confirm_label = match (locale, revert_files) {
        (Locale::ZhCn, true) => "撤回并还原 ↵",
        (Locale::ZhCn, false) => "撤回对话 ↵",
        (Locale::EnUs, true) => "Undo & revert ↵",
        (Locale::EnUs, false) => "Rewind chat ↵",
    };

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("undo-confirm-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.cancel_pending_undo();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            crate::ui::controls::style_dialog_panel(
                v_flex()
                    .id("undo-confirm-modal")
                    .w(px(460.0))
                    .max_w(px(500.0))
                    .p_6()
                    .gap_4()
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation()),
                palette,
            )
                // Header: Title + Close button
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_size(palette.fonts.lg)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title_text),
                        )
                        .child(
                            icon_button(
                                "undo-confirm-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(tr(locale, "Close", "关闭"))
                            .tooltip(tr(locale, "Close (Esc)", "关闭 (Esc)"))
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.cancel_pending_undo();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Description copy
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .text_color(palette.text_secondary)
                        .child(desc_text),
                )
                // Optional file revert checkbox + changed file list
                .when(has_file_revert, |col| {
                    col.child(
                        v_flex()
                            .gap_2()
                            .child(
                                Checkbox::new("undo-revert-files-checkbox")
                                    .checked(revert_files)
                                    .label(checkbox_label)
                                    .on_click(move |checked, _, cx| {
                                        let next = *checked;
                                        st_checkbox.update(cx, |s, cx| {
                                            if let Some(ref mut p) = s.store.pending_undo_confirm {
                                                p.revert_files = next;
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                v_flex()
                                    .id("undo-files-scroll")
                                    .max_h(px(160.0))
                                    .overflow_y_scrollbar()
                                    .gap_1p5()
                                    .pl_0p5()
                                    .children(changed_files.into_iter().map(|f| {
                                        let short_name = std::path::Path::new(&f.path)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or(&f.path)
                                            .to_owned();
                                        let name_color = if revert_files {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        };
                                        let add_color = if revert_files {
                                            palette.diff_add_fg
                                        } else {
                                            palette.text_muted
                                        };
                                        let del_color = if revert_files {
                                            palette.diff_del_fg
                                        } else {
                                            palette.text_muted
                                        };
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(crate::ui::file_icons::render_file_type_icon(
                                                &f.path,
                                                palette.icon(13.0),
                                                palette,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(name_color)
                                                    .truncate()
                                                    .child(short_name),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(add_color)
                                                            .child(format!("+{}", f.added)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(del_color)
                                                            .child(format!("-{}", f.removed)),
                                                    ),
                                            )
                                    })),
                            ),
                    )
                })
                // Honest scope notices for tracked-file restoration, external ACP session rebuild,
                // and isolated Task Worktrees.
                .when(has_file_revert && revert_files, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                "仅还原已跟踪文件的变更（自动保存备份 SHA）；新建的未跟踪文件将保留。"
                            } else {
                                "Only tracked file edits are restored (with an automatic backup SHA); newly created untracked files are kept."
                            }),
                    )
                })
                .when(has_acp_context, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                "外部 ACP 智能体将重建干净会话并携带回退点之前的历史记录。"
                            } else {
                                "External ACP agents will open a clean session seeded with pre-rewind history."
                            }),
                    )
                })
                .when(has_worktrees_in_range, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                "该区间内创建的独立任务工作树（Worktree）分支不会自动删除，可在工作树面板手动清理。"
                            } else {
                                "Isolated Task Worktree branches created in this range will not be auto-deleted; remove them manually in the Worktree panel if needed."
                            }),
                    )
                })
                // Attachment restore hint
                .when(attachment_count > 0, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                format!(
                                    "原提示词和 {attachment_count} 个附件将回到输入框以便重新编辑。"
                                )
                            } else {
                                format!(
                                    "Your prompt and {attachment_count} attachment(s) will return to the input box."
                                )
                            }),
                    )
                })
                // Footer actions
                .child(
                    h_flex()
                        .pt_1()
                        .items_center()
                        .justify_end()
                        .gap_2p5()
                        .child(
                            action_button(
                                "undo-confirm-cancel",
                                cancel_label,
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.cancel_pending_undo();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "undo-confirm-ok",
                                confirm_label,
                                ControlTone::Danger,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                let reverted = st_confirm
                                    .update(cx, AppState::confirm_pending_undo);
                                if let Some(rev) = reverted {
                                    inp_confirm.update(cx, |inp, cx| {
                                        set_textarea_and_focus_end(inp, rev.text, window, cx);
                                    });
                                }
                            }),
                        ),
                )
                .test_support(),
            "anim-undo-confirm-modal",
        ))
        .test_support()
}

