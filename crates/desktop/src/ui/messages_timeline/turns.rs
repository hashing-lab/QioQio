use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_user_message(
    app_state: &Entity<AppState>,
    _composer_input: &Entity<TextareaState>,
    id: &str,
    text: &str,
    chips: &[ContextChip],
    timestamp: &str,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let copy_user = text.to_string();
    let copy_btn_text = text.to_string();
    let revert_msg_id = id.to_string();
    let st_copy = app_state.clone();
    let st_copy_btn = app_state.clone();
    let st_revert = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("usr-{id}").into()))
        .w_full()
        .items_end()
        .gap_1()
        .child(
            v_flex()
                .id(ElementId::Name(format!("usr-bubble-{id}").into()))
                .max_w(px(620.0))
                .px_4()
                .py_3()
                .gap_2()
                .rounded_2xl()
                .bg(palette.bg_message_user)
                .border_1()
                .border_color(palette.border_subtle.opacity(0.75))
                .when(!chips.is_empty(), |this| {
                    this.child(h_flex().flex_wrap().gap_1p5().children(chips.iter().map(|chip| {
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py(px(2.0))
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                Icon::new(match chip.kind {
                                    ContextChipKind::Skill => LucideIcon::Sparkles,
                                    ContextChipKind::PullRequest => LucideIcon::GitPullRequest,
                                    _ => LucideIcon::FileText,
                                })
                                .size(palette.icon(11.0))
                                .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(11.5))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.accent)
                                    .child(chip.label.clone()),
                            )
                            .when(!chip.detail.is_empty(), |r| {
                                r.child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(chip.detail.clone()),
                                )
                            })
                    })))
                })
                .child(
                    TextView::markdown(
                        ElementId::Name(format!("usr-sel-{id}").into()),
                        text.to_string(),
                    )
                    .selectable(true)
                    .style(markdown_text_view_style(palette))
                    .inline_code_style(markdown_inline_code_refinement(palette))
                    .blockquote_style(markdown_blockquote_refinement(palette))
                    .line_height(gpui_kit::relative(1.65))
                    .text_size(palette.fonts.body)
                    .text_color(palette.text_primary),
                )
                .context_menu(move |menu, _, _| {
                    let msg = copy_user.clone();
                    let st = st_copy.clone();
                    menu.item(
                        PopupMenuItem::new(tr(locale, "Copy message", "复制消息"))
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(msg.clone()));
                                st.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "Copied message", "已复制消息"),
                                        None,
                                    );
                                    cx.notify();
                                });
                            }),
                    )
                }),
        )
        // Right-aligned user action bar: `[time] [Copy] [Revert]`
        .child(
            h_flex()
                .pr_1()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(timestamp.to_string()),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("usr-copy-btn-{id}").into()))
                        .cursor_pointer()
                        .size(px(24.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(move |window, cx| {
                            Tooltip::new(tr(locale, "Copy prompt", "复制提示词")).build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_btn_text.clone()));
                            st_copy_btn.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied message", "已复制消息"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(palette.icon(13.5))
                                .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("usr-revert-btn-{id}").into()))
                        .cursor_pointer()
                        .size(px(24.0))
                        .rounded_md()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .tooltip(|window, cx| {
                            Tooltip::new("Undo to this point").build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let mid = revert_msg_id.clone();
                            st_revert.update(cx, |s, cx| {
                                s.store.request_undo_to_user_message(&mid);
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Undo2)
                                .size(palette.icon(13.5))
                                .text_color(palette.text_muted),
                        )
                        .test_support(),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_session_handoff_card(
    app_state: &Entity<AppState>,
    id: &str,
    from_backend: AgentBackend,
    to_backend: AgentBackend,
    source_title: &str,
    message_count: usize,
    turn_count: usize,
    payload: &str,
    status: HandoffStatus,
    timestamp: &str,
    expanded: bool,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let toggle_id = id.to_owned();
    let copy_payload = payload.to_owned();
    let st_toggle = app_state.clone();
    let st_copy = app_state.clone();

    let (status_fg, status_bg, stripe_color) = match status {
        HandoffStatus::Pending => (
            palette.status_running,
            palette.accent_soft,
            palette.status_running,
        ),
        HandoffStatus::Delivered => (palette.success, palette.success_soft, palette.accent),
        HandoffStatus::Failed => (palette.danger, palette.danger_soft, palette.danger),
    };

    let meta_summary = match locale {
        Locale::ZhCn => {
            if expanded {
                format!("{source_title} · 已压缩 {message_count} 条消息 / {turn_count} 轮上下文")
            } else {
                format!(
                    "{source_title} · 已折叠内部交接摘要（{message_count} 条消息 / {turn_count} 轮）"
                )
            }
        }
        Locale::EnUs => {
            if expanded {
                format!("{source_title} · {message_count} messages / {turn_count} turns compressed")
            } else {
                format!(
                    "{source_title} · Compressed handoff context collapsed ({message_count} msgs / {turn_count} turns)"
                )
            }
        }
    };

    h_flex()
        .id(ElementId::Name(format!("handoff-card-{id}").into()))
        .w_full()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(div().w(px(3.0)).flex_shrink_0().bg(stripe_color))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("handoff-toggle-{id}").into()))
                        .cursor_pointer()
                        .px_3p5()
                        .py_2p5()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.65)))
                        .on_click(move |_, _, cx| {
                            let tid = toggle_id.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_handoff_expanded(&tid);
                                cx.notify();
                            });
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(LucideIcon::ArrowRightLeft)
                                                        .size(palette.icon(13.5))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(tr(
                                                            locale,
                                                            "Session Handoff",
                                                            "会话交接",
                                                        )),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py(px(2.0))
                                                .rounded_md()
                                                .bg(palette.bg_canvas)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(render_agent_runtime_icon(
                                                    from_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_secondary)
                                                        .child(from_backend.display_name()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child("→"),
                                                )
                                                .child(render_agent_runtime_icon(
                                                    to_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(to_backend.display_name()),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(meta_summary),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("handoff-status-{id}").into(),
                                        ))
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded_md()
                                        .bg(status_bg)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(status_fg)
                                        .child(status.label_for(locale))
                                        .test_support(),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(timestamp.to_owned()),
                                )
                                .child(
                                    Icon::new(if expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(palette.icon(13.0))
                                    .text_color(palette.text_muted),
                                ),
                        )
                        .test_support(),
                )
                .when(expanded, |col| {
                    col.child(motion::animate_expand_reveal(
                        v_flex()
                            .id(ElementId::Name(format!("handoff-body-{id}").into()))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_code)
                            .px_3p5()
                            .py_3()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Internal Compressed Summary & Instructions",
                                                "内部压缩摘要与交接指令",
                                            )),
                                    )
                                    .child(
                                        action_button(
                                            ElementId::Name(
                                                format!("handoff-copy-{id}").into(),
                                            ),
                                            t(locale, UiText::ActionCopy),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Copy))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_payload.clone(),
                                            ));
                                            st_copy.update(cx, |s, cx| {
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(
                                                        locale,
                                                        "Copied handoff context",
                                                        "已复制交接上下文",
                                                    ),
                                                    None,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    ),
                            )
                            .child(
                                TextView::markdown(
                                    ElementId::Name(format!("handoff-md-{id}").into()),
                                    payload.to_owned(),
                                )
                                .selectable(true)
                                .style(markdown_text_view_style(palette))
                                .inline_code_style(markdown_inline_code_refinement(palette))
                                .blockquote_style(markdown_blockquote_refinement(palette))
                                .line_height(gpui_kit::relative(1.6))
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary),
                            )
                            .test_support(),
                        ElementId::Name(format!("anim-handoff-body-{id}").into()),
                    ))
                }),
        )
        .test_support()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_assistant_turn(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
    agent_backend: Option<AgentBackend>,
    thinking: Option<ThinkingBlock>,
    work_log: Vec<WorkLogEntry>,
    work_log_collapsed: bool,
    markdown: &str,
    is_streaming: bool,
    duration_ms: u64,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    highlighter: &SyntaxHighlighter,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let turn_id_thinking = id.to_string();
    let turn_id_wl = id.to_string();
    let st_think = app_state.clone();
    let st_wl = app_state.clone();
    let copy_text = markdown.to_string();
    let ctx_copy_text = markdown.to_string();
    let ctx_turn_id = id.to_string();
    let ctx_has_work_log = !work_log.is_empty();
    let st_ctx = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("asst-{id}").into()))
        .w_full()
        .gap_3()
        .context_menu(move |menu, _, _| {
            let md = ctx_copy_text.clone();
            let st_cp = st_ctx.clone();
            let st_tog = st_ctx.clone();
            let tid = ctx_turn_id.clone();
            let mut m = menu.item(
                PopupMenuItem::new(tr(locale, "Copy response (Markdown)", "复制回复 (Markdown)"))
                    .icon(Icon::new(LucideIcon::Copy))
                    .disabled(md.trim().is_empty())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                        st_cp.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied response", "已复制回复"),
                                None,
                            );
                            cx.notify();
                        });
                    }),
            );
            if ctx_has_work_log {
                m = m.item(
                    PopupMenuItem::new(tr(locale, "Toggle work log", "展开/收起执行记录"))
                        .icon(Icon::new(LucideIcon::Terminal))
                        .on_click(move |_, _, cx| {
                            let id = tid.clone();
                            st_tog.update(cx, |s, cx| {
                                s.store.toggle_work_log_collapsed(&id);
                                cx.notify();
                            });
                        }),
                );
            }
            m
        })
        // Clean T3 Code Thinking / Working row (Image 6)
        .when_some(thinking, |this, tb| {
            this.child(
                v_flex()
                    .gap_1p5()
                    .when(tb.is_active, |col| {
                        col.child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::EnUs => format!(
                                        "Working for {:.0}s",
                                        tb.duration_ms as f64 / 1000.0
                                    ),
                                    Locale::ZhCn => format!(
                                        "正在处理 {:.0}s",
                                        tb.duration_ms as f64 / 1000.0
                                    ),
                                }),
                        )
                        .child(div().h(px(1.0)).w_full().bg(palette.border_subtle))
                    })
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("think-hdr-{id}").into()))
                            .cursor_pointer()
                            .items_center()
                            .gap_1p5()
                            .on_click(move |_, _, cx| {
                                let tid = turn_id_thinking.clone();
                                st_think.update(cx, |s, cx| {
                                    s.store.toggle_thinking_expanded(&tid);
                                    cx.notify();
                                });
                            })
                            .child(if tb.is_active {
                                motion::animate_pulse(
                                    Icon::new(LucideIcon::Brain)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.accent),
                                    ElementId::Name(format!("anim-think-{id}").into()),
                                    0.4,
                                    1300,
                                )
                                .into_any_element()
                            } else {
                                Icon::new(if tb.expanded {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(palette.icon(13.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                            })
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(if tb.is_active {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(if tb.is_active {
                                        if locale == Locale::ZhCn {
                                            "思考中".to_string()
                                        } else {
                                            "Thinking".to_string()
                                        }
                                    } else if locale == Locale::ZhCn {
                                        format!("已思考 {:.1}s", tb.duration_ms as f64 / 1000.0)
                                    } else {
                                        format!(
                                            "Thought for {:.1}s",
                                            tb.duration_ms as f64 / 1000.0
                                        )
                                    }),
                            ),
                    )
                    .when(tb.expanded, |box_el| {
                        box_el.child(motion::animate_expand_reveal(
                            div()
                                .pl_4()
                                .border_l_2()
                                .border_color(palette.border)
                                .child(
                                    TextView::markdown(
                                        ElementId::Name(format!("think-sel-{id}").into()),
                                        tb.text,
                                    )
                                    .selectable(true)
                                    .style(markdown_text_view_style(palette))
                                    .inline_code_style(markdown_inline_code_refinement(palette))
                                    .blockquote_style(markdown_blockquote_refinement(palette))
                                    .line_height(gpui_kit::relative(1.6))
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted),
                                ),
                            ElementId::Name(format!("anim-think-body-{id}").into()),
                        ))
                    }),
            )
        })
        // Grouped WorkLog accordion ("Worked for Xs · N steps")
        .when(!work_log.is_empty(), |this| {
            let total_ms: u64 = work_log.iter().map(|w| w.duration_ms).sum();
            let running = work_log
                .iter()
                .filter(|w| w.status == ToolStatus::Running)
                .count();
            let step_count = work_log.len();
            this.child(
                v_flex()
                    .rounded_xl()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wl-hdr-{id}").into()))
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .on_click(move |_, _, cx| {
                                let tid = turn_id_wl.clone();
                                st_wl.update(cx, |s, cx| {
                                    s.store.toggle_work_log_collapsed(&tid);
                                    cx.notify();
                                });
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(if work_log_collapsed {
                                            LucideIcon::ChevronRight
                                        } else {
                                            LucideIcon::ChevronDown
                                        })
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(if running > 0 {
                                                match locale {
                                                    Locale::EnUs => format!(
                                                        "Working ({running} active · {step_count} steps)"
                                                    ),
                                                    Locale::ZhCn => format!(
                                                        "执行中（{running} 项进行中 · 共 {step_count} 步）"
                                                    ),
                                                }
                                            } else {
                                                match locale {
                                                    Locale::EnUs => format!(
                                                        "Worked for {:.1}s · {step_count} steps",
                                                        total_ms as f64 / 1000.0
                                                    ),
                                                    Locale::ZhCn => format!(
                                                        "已执行 {:.1}s · {step_count} 步",
                                                        total_ms as f64 / 1000.0
                                                    ),
                                                }
                                            }),
                                    ),
                            ),
                    )
                    .when(!work_log_collapsed, |box_el| {
                        box_el.child(motion::animate_expand_reveal(
                            v_flex()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .children(work_log.into_iter().map(|entry| {
                                    render_work_log_row(app_state, id, entry, palette, locale)
                                })),
                            ElementId::Name(format!("anim-wl-body-{id}").into()),
                        ))
                    }),
            )
        })
        // Hybrid Markdown Body: selectable `TextView::markdown` (prose + GFM tables) + selectable Tree-sitter CodeBlocks
        .child(
            v_flex()
                .gap_3p5()
                .when(!markdown.trim().is_empty(), |col| {
                    let segments = split_markdown_preserving_tables(markdown);
                    let st_tbl = app_state.clone();
                    col.children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
                        MarkdownSegment::Prose(chunk) => div()
                            .w_full()
                            .min_w_0()
                            .child(
                                render_selectable_markdown_chunk(
                                    &st_tbl,
                                    &format!("asst-md-{id}-{idx}"),
                                    chunk,
                                    palette.fonts.body,
                                    palette.text_primary,
                                    gpui_kit::relative(1.65),
                                    palette,
                                    locale,
                                ),
                            )
                            .into_any_element(),
                        MarkdownSegment::CodeBlock { language, code } => {
                            render_treesitter_code_card(
                                app_state,
                                &format!("{id}-{idx}"),
                                &language,
                                &code,
                                highlighter,
                                palette,
                                locale,
                            )
                        }
                        MarkdownSegment::Table { .. } => div().into_any_element(),
                    }))
                })
                .when(is_streaming, |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(motion::animate_pulse(
                                div().w(px(6.0)).h(px(14.0)).rounded_xs().bg(palette.accent),
                                ElementId::Name(format!("anim-stream-cur-{id}").into()),
                                0.2,
                                900,
                            ))
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        "输出中…"
                                    } else {
                                        "Streaming..."
                                    }),
                            ),
                    )
                }),
        )
        // Minimalist Assistant Action Bar (Left: `[Copy] [Fork] · elapsed`, Right: brand icon + model + hover metrics)
        .child({
            let st_cp = app_state.clone();
            let st_fork = app_state.clone();
            let fork_turn_id = id.to_string();
            let elapsed_label = if duration_ms >= 1000 {
                format!("{:.1}s", duration_ms as f64 / 1000.0)
            } else if is_streaming {
                if locale == Locale::ZhCn {
                    "输出中".to_owned()
                } else {
                    "streaming".to_owned()
                }
            } else if locale == Locale::ZhCn {
                "刚刚".to_owned()
            } else {
                "just now".to_owned()
            };
            let model_clean = model_id.trim();
            let model_display = if model_clean.is_empty() {
                tr(locale, "Default model", "默认模型").to_owned()
            } else {
                model_clean.to_owned()
            };
            let has_tokens = tokens_in > 0 || tokens_out > 0;
            let token_tooltip = match locale {
                Locale::EnUs => format!(
                    "{tokens_in} in · {tokens_out} out ({cached_tokens} cached) · ${cost_usd:.4}"
                ),
                Locale::ZhCn => format!(
                    "输入 {tokens_in} · 输出 {tokens_out}（缓存 {cached_tokens}）· ${cost_usd:.4}"
                ),
            };
            h_flex()
                .pt_0p5()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("copy-turn-{id}").into()))
                                .cursor_pointer()
                                .size(px(26.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(t(locale, UiText::ActionCopy)).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    st_cp.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied response", "已复制回复"),
                                            None,
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("fork-turn-{id}").into()))
                                .cursor_pointer()
                                .size(px(26.0))
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(t(locale, UiText::ActionFork)).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    let tid = fork_turn_id.clone();
                                    st_fork.update(cx, |s, cx| {
                                        s.store.fork_thread_at_item(&tid);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::GitFork)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            div()
                                .pl_1()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(elapsed_label),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .when_some(agent_backend, |row, backend| {
                            row.child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(render_agent_runtime_icon(
                                        backend,
                                        palette.icon(12.5),
                                        palette,
                                    ))
                                    .child(backend.display_name()),
                            )
                            .child(div().text_color(palette.text_muted).child("·"))
                        })
                        .child(if model_clean.is_empty() {
                            Icon::new(LucideIcon::Cpu)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                        } else {
                            let brand = BrandIcon::for_provider_or_model(model_clean);
                            render_brand_icon(brand, palette.icon(12.0), palette)
                        })
                        .child(model_display)
                        .when(has_tokens, |row| {
                            row.child(
                                div()
                                    .id(ElementId::Name(format!("turn-tok-{id}").into()))
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(palette.bg_surface)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(token_tooltip.clone()).build(window, cx)
                                    })
                                    .child(format!("{} tok", tokens_in + tokens_out)),
                            )
                        }),
                )
        })
}

pub(super) fn render_work_log_row(
    app_state: &Entity<AppState>,
    turn_id: &str,
    entry: WorkLogEntry,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let tid = turn_id.to_string();
    let eid = entry.id.clone();
    let st = app_state.clone();
    let st_diff = app_state.clone();

    let status_color = match entry.status {
        ToolStatus::Running => palette.accent,
        ToolStatus::Success => palette.success,
        ToolStatus::Failed => palette.danger,
    };
    let icon = match entry.kind {
        ToolKind::Read => LucideIcon::FileText,
        ToolKind::Search => LucideIcon::Search,
        ToolKind::Edit | ToolKind::Write => LucideIcon::FileCode,
        ToolKind::Bash => LucideIcon::Terminal,
        ToolKind::SubAgent => LucideIcon::Bot,
        ToolKind::Mcp => LucideIcon::Cpu,
    };

    v_flex()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .id(ElementId::Name(format!("wl-row-{turn_id}-{}", entry.id).into()))
                .cursor_pointer()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .hover(|s| s.bg(palette.bg_row_hover))
                .on_click(move |_, _, cx| {
                    let t = tid.clone();
                    let e = eid.clone();
                    st.update(cx, |s, cx| {
                        s.store.toggle_work_log_entry_expanded(&t, &e);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .overflow_hidden()
                        .child(div().size(px(6.0)).rounded_full().bg(status_color))
                        .child(if let Some(sub_agent) = entry.delegated_agent {
                            render_agent_runtime_icon(sub_agent, palette.icon(13.0), palette)
                        } else {
                            Icon::new(icon)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted)
                                .into_any_element()
                        })
                        .when_some(entry.delegated_agent, |row, sub_agent| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .text_size(palette.fs(10.0))
                                    .text_color(palette.text_secondary)
                                    .child(match locale {
                                        Locale::ZhCn => format!("委派 · {}", sub_agent.display_name()),
                                        Locale::EnUs => format!("Delegated · {}", sub_agent.display_name()),
                                    }),
                            )
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(entry.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(entry.target.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_shrink_0()
                        .when_some(entry.diff_stats, |this, (add, del)| {
                            this.child(
                                h_flex()
                                    .gap_1()
                                    .text_size(palette.fs(11.0))
                                    .child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{add}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("-{del}")),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(format!("{}ms", entry.duration_ms)),
                        ),
                ),
        )
        .when(entry.expanded, |this| {
            let st_wl_cp = app_state.clone();
            let copy_wl_detail = if entry.detail_output.trim().is_empty() {
                entry.summary.clone()
            } else {
                format!("{}\n\n{}", entry.summary, entry.detail_output)
            };
            this.child(
                v_flex()
                    .px_4()
                    .py_2p5()
                    .gap_2()
                    .bg(palette.bg_code)
                    .child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        BaseTextView::markdown(
                                            ElementId::Name(
                                                format!("wl-sum-{turn_id}-{}", entry.id).into(),
                                            ),
                                            entry.summary.clone(),
                                        )
                                        .selectable(true)
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("wl-copy-{turn_id}-{}", entry.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .gap_1()
                                    .items_center()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_wl_detail.clone(),
                                        ));
                                        st_wl_cp.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied output", "已复制输出"),
                                                None,
                                            );
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Copy)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(t(locale, UiText::ActionCopy)),
                                    ),
                            ),
                    )
                    .when(!entry.detail_output.trim().is_empty(), |box_el| {
                        let out_style = BaseTextViewStyle::default()
                            .with_foreground(palette.text_muted)
                            .with_selection(palette.accent.opacity(0.25))
                            .with_code_background(gpui_kit::transparent_black())
                            .with_border(gpui_kit::transparent_black())
                            .with_paragraph_gap(gpui_kit::rems(0.0))
                            .with_code_block(
                                StyleRefinement::default()
                                    .p_0()
                                    .border_0()
                                    .bg(gpui_kit::transparent_black())
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fs(11.0))
                                    .line_height(gpui_kit::relative(1.5))
                                    .text_color(palette.text_muted),
                            );
                        box_el.child(
                            div()
                                .id(ElementId::Name(
                                    format!("wl-out-scroll-{turn_id}-{}", entry.id).into(),
                                ))
                                .w_full()
                                .min_w_0()
                                .child(
                                    BaseTextView::markdown(
                                        ElementId::Name(
                                            format!("wl-out-{turn_id}-{}", entry.id).into(),
                                        ),
                                        wrap_in_markdown_fence(&entry.detail_output),
                                    )
                                    .selectable(true)
                                    .style(out_style),
                                ),
                        )
                    })
                    .when(entry.diff_stats.is_some(), |inner| {
                        inner.child(
                            h_flex().justify_end().child(
                                action_button(
                                    ElementId::Name(
                                        format!("wl-open-diff-{}", entry.id).into(),
                                    ),
                                    tr(locale, "View in Diff", "查看变更"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Diff))
                                .on_click(move |_, _, cx| {
                                    st_diff.update(cx, |s, cx| {
                                        s.store.right_dock_open = true;
                                        s.store.right_dock_tab = RightDockTab::Diff;
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                    }),
            )
        })
}

