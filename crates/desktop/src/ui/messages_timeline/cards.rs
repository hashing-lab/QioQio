use super::*;

mod approval;
mod interaction_surface;
mod schedule_proposal;
pub(crate) use interaction_surface::{is_pending_dock_item, render_pending_dock};
use interaction_surface::{interaction_body, interaction_footer, interaction_surface};
pub(super) use schedule_proposal::render_schedule_proposal_card;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_approval_card_item(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    resolution: Option<ApprovalDecision>,
    participant: Option<&ParticipantTag>,
    allow_session: bool,
    allow_session_all: bool,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    render_approval_card_item_ex(
        app_state,
        id,
        tier,
        tool_name,
        target,
        preview,
        reason,
        resolution,
        participant,
        allow_session,
        allow_session_all,
        false,
        expanded,
        palette,
        locale,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_approval_card_item_ex(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    resolution: Option<ApprovalDecision>,
    participant: Option<&ParticipantTag>,
    allow_session: bool,
    allow_session_all: bool,
    docked: bool,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let card = approval::render_approval_card(
        app_state,
        id,
        tier,
        tool_name,
        target,
        preview,
        reason,
        resolution,
        allow_session,
        allow_session_all,
        docked,
        expanded,
        palette,
        locale,
    );
    let Some(tag) = participant else {
        return card.into_any_element();
    };
    v_flex()
        .w_full()
        .when(!docked, gpui_kit::Styled::gap_1)
        .child(
            h_flex()
                .id(ElementId::Name(format!("appr-participant-{id}").into()))
                .items_center()
                .gap_1p5()
                .when(docked, |row| row.px_4().pt_2p5())
                .when(!docked, gpui_kit::Styled::px_1)
                .child(crate::ui::room::render_participant_badge(
                    tag,
                    ElementId::Name(format!("appr-participant-badge-{id}").into()),
                    true,
                    palette,
                ))
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "requested approval", "发起审批请求")),
                )
                .test_support(),
        )
        .child(card)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_checkpoint_marker(
    app_state: &Entity<AppState>,
    id: &str,
    turn_index: usize,
    git_ref: &str,
    files_changed: usize,
    added: usize,
    removed: usize,
    summary: &str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_diff = app_state.clone();
    let st_restore = app_state.clone();
    let git_ref_owned = git_ref.to_string();
    let metadata_size = palette.fonts.xs;
    let summary = summary.trim();
    let summary = (!summary.is_empty() && !summary.starts_with("Auto-checkpoint before turn"))
        .then(|| SharedString::from(summary.to_owned()));
    let heading = match locale {
        Locale::EnUs => format!("Checkpoint #{turn_index}"),
        Locale::ZhCn => format!("检查点 #{turn_index}"),
    };
    let file_count = match locale {
        Locale::EnUs if files_changed == 1 => "1 file".to_owned(),
        Locale::EnUs => format!("{files_changed} files"),
        Locale::ZhCn => format!("{files_changed} 个文件"),
    };

    h_flex()
        .w_full()
        .min_w_0()
        .py_1()
        .child(
            h_flex()
                .id(ElementId::Name(format!("cp-card-{id}").into()))
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2p5()
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(LucideIcon::FileDiff)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    inline_label(heading, metadata_size, palette)
                                        .whitespace_nowrap()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary),
                                ),
                        )
                        .child(
                            inline_label(file_count, metadata_size, palette)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_color(palette.text_secondary),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    inline_label(format!("+{added}"), metadata_size, palette)
                                        .whitespace_nowrap()
                                        .text_color(palette.diff_add_fg),
                                )
                                .child(
                                    inline_label(format!("-{removed}"), metadata_size, palette)
                                        .whitespace_nowrap()
                                        .text_color(palette.diff_del_fg),
                                ),
                        )
                        .when_some(summary, |row, summary| {
                            let tooltip = summary.clone();
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(metadata_size)
                                    .text_color(palette.text_muted)
                                    .child("·"),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .id(ElementId::Name(format!("cp-summary-{id}").into()))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tooltip.clone()).build(window, cx)
                                    })
                                    .child(
                                        inline_label(summary, metadata_size, palette)
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(palette.text_secondary),
                                    ),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                ElementId::Name(format!("cp-diff-{id}").into()),
                                tr(locale, "View changes", "查看变更"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_diff.update(cx, |s, cx| {
                                    s.store.diff_scope = DiffScope::Checkpoint(turn_index);
                                    s.store.activate_dock_item(
                                        crate::state::app_state::right_tabs::DockItem::Tool(
                                            RightDockTab::Diff,
                                        ),
                                    );
                                    s.refresh_live_git_diff(cx);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                ElementId::Name(format!("cp-restore-{id}").into()),
                                tr(locale, "Restore", "还原"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let gref = git_ref_owned.clone();
                                st_restore.update(cx, |s, cx| {
                                    s.restore_checkpoint_live(turn_index, gref, cx);
                                });
                            }),
                        ),
                ),
        )
}

fn compact_one_line_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(in crate::ui::messages_timeline) fn render_ask_user_footer(
    app_state: &Entity<AppState>,
    id: &str,
    palette: &DesktopPalette,
    locale: Locale,
) -> gpui_kit::Div {
    let cid_sub = id.to_string();
    let st_sub = app_state.clone();
    interaction_footer().child(
        action_button(
            ElementId::Name(format!("ask-submit-{id}").into()),
            tr(locale, "Submit Answer", "提交回答"),
            ControlTone::Primary,
            ControlSize::Compact,
            palette,
        )
        .on_click(move |_, _, cx| {
            let c = cid_sub.clone();
            st_sub.update(cx, |s, cx| {
                s.store.submit_ask_user(&c);
                cx.notify();
            });
        }),
    )
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::messages_timeline) fn render_ask_user_fused_composer_footer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    id: &str,
    _multi_select: bool,
    has_options: bool,
    input_focused: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> gpui_kit::Div {
    let cid_sub = id.to_string();
    let cid_skip = id.to_string();
    let cid_explain = id.to_string();
    let cid_stop = id.to_string();
    let st_sub = app_state.clone();
    let st_skip = app_state.clone();
    let st_explain = app_state.clone();
    let st_stop = app_state.clone();
    let inp_sub = composer_input.clone();
    let inp_skip = composer_input.clone();
    let inp_explain = composer_input.clone();
    let inp_stop = composer_input.clone();

    v_flex()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .child(
            div()
                .id(ElementId::Name(format!("ask-input-wrap-{id}").into()))
                .w_full()
                .min_w_0()
                .px_1p5()
                .py_0p5()
                .rounded(palette.controls.radius_lg)
                .bg(palette.bg_terminal)
                .border_1()
                .border_color(if input_focused {
                    palette.border_focus
                } else {
                    palette.border_subtle
                })
                .child(
                    crate::ui::context_menu::with_textarea_edit_context_menu(
                        Textarea::new(composer_input)
                            .appearance(false)
                            .bordered(false),
                        composer_input,
                        app_state,
                    ),
                )
                .test_support(),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .flex_wrap()
                        .gap_0p5()
                        .ml(px(-8.0))
                        .child(
                            action_button(
                                ElementId::Name(format!("ask-skip-{id}").into()),
                                tr(locale, "Skip", "跳过"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .px_2()
                            .tooltip(tr(
                                locale,
                                "Skip this question and let QioQio proceed with its recommended default",
                                "跳过此问题，让 QioQio 采用推荐默认值继续",
                            ))
                            .on_click(move |_, window, cx| {
                                let c = cid_skip.clone();
                                if !inp_skip.read(cx).value().is_empty() {
                                    inp_skip.update(cx, |inp, cx| inp.set_value("", window, cx));
                                }
                                st_skip.update(cx, |s, cx| {
                                    s.store.clear_active_composer_draft_text();
                                    s.store.dismiss_composer_popup();
                                    s.store.skip_ask_user(&c);
                                    cx.notify();
                                });
                            }),
                        )
                        .when(has_options, |row| {
                            row.child(
                                action_button(
                                    ElementId::Name(format!("ask-explain-{id}").into()),
                                    tr(locale, "Explain", "解释选项"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .px_2()
                                .tooltip(tr(
                                    locale,
                                    "Ask QioQio to explain each option's pros/cons before deciding",
                                    "让 QioQio 先通俗解释各选项优缺点，再重新确认",
                                ))
                                .on_click(move |_, window, cx| {
                                    let c = cid_explain.clone();
                                    if !inp_explain.read(cx).value().is_empty() {
                                        inp_explain
                                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                                    }
                                    st_explain.update(cx, |s, cx| {
                                        s.store.clear_active_composer_draft_text();
                                        s.store.dismiss_composer_popup();
                                        s.store.explain_ask_user_options(&c);
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            div()
                                .w(px(1.0))
                                .h(px(12.0))
                                .mx_1()
                                .bg(palette.border_subtle),
                        )
                        .child(
                            action_button(
                                ElementId::Name(format!("ask-stop-{id}").into()),
                                tr(locale, "Stop", "中断"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .px_2()
                            .tooltip(tr(
                                locale,
                                "Interrupt and cancel the current turn",
                                "中断并停止当前回合",
                            ))
                            .on_click(move |_, window, cx| {
                                let c = cid_stop.clone();
                                if !inp_stop.read(cx).value().is_empty() {
                                    inp_stop.update(cx, |inp, cx| inp.set_value("", window, cx));
                                }
                                st_stop.update(cx, |s, cx| {
                                    s.store.clear_active_composer_draft_text();
                                    s.store.dismiss_composer_popup();
                                    s.store.interrupt_ask_user(&c);
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("ask-submit-{id}").into()),
                        tr(locale, "Submit Answer", "提交回答"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, window, cx| {
                        let c = cid_sub.clone();
                        let raw =
                            crate::ui::composer::expanded_paste_text(&inp_sub.read(cx).content());
                        if !raw.is_empty() {
                            inp_sub.update(cx, |inp, cx| inp.set_value("", window, cx));
                        }
                        st_sub.update(cx, |s, cx| {
                            s.store.clear_active_composer_draft_text();
                            s.store.dismiss_composer_popup();
                            s.store.submit_ask_user_with_note(&c, Some(raw));
                            cx.notify();
                        });
                    }),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_ask_user_options_list(
    app_state: &Entity<AppState>,
    id: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    multi_select: bool,
    submitted: bool,
    palette: &DesktopPalette,
) -> gpui_kit::Div {
    let hover_bg = palette.bg_row_hover;
    let mut list = v_flex().w_full().min_w_0();
    let mut prev_selected = false;

    for (idx, opt) in options.iter().enumerate() {
        let selected = selected_ids.iter().any(|s| s == &opt.id);
        let has_desc = !opt.description.trim().is_empty();
        let cid = id.to_string();
        let oid = opt.id.clone();
        let st = app_state.clone();

        if idx > 0 {
            if selected || prev_selected {
                list = list.child(div().h(px(2.0)));
            } else {
                list = list.child(
                    div()
                        .w_full()
                        .px_2()
                        .child(div().w_full().h(px(1.0)).bg(palette.border_subtle.opacity(0.5))),
                );
            }
        }
        prev_selected = selected;

        let indicator = if multi_select {
            div()
                .flex_shrink_0()
                .mt(px(3.5))
                .size(px(15.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if selected {
                    palette.accent
                } else {
                    palette.text_muted.opacity(0.55)
                })
                .bg(if selected {
                    palette.accent
                } else {
                    gpui_kit::transparent_black()
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.child(
                        Icon::new(LucideIcon::Check)
                            .size(palette.icon(10.0))
                            .text_color(palette.on_accent),
                    )
                })
        } else {
            div()
                .flex_shrink_0()
                .mt(px(3.5))
                .size(px(15.0))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    palette.accent
                } else {
                    palette.text_muted.opacity(0.55)
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.child(div().size(px(6.5)).rounded_full().bg(palette.accent))
                })
        };

        let row = h_flex()
            .id(ElementId::Name(format!("ask-{id}-{}", opt.id).into()))
            .w_full()
            .min_w_0()
            .px_2()
            .py_2()
            .gap_2p5()
            .items_start()
            .rounded(palette.controls.radius_lg)
            .when(selected, |row| row.bg(palette.accent_soft))
            .when(!submitted, |row| {
                row.cursor_pointer()
                    .when(!selected, |r| r.hover(move |s| s.bg(hover_bg)))
                    .on_click(move |_, _, cx| {
                        let c = cid.clone();
                        let o = oid.clone();
                        st.update(cx, |s, cx| {
                            s.store.toggle_ask_user_option(&c, &o);
                            cx.notify();
                        });
                    })
            })
            .child(indicator)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(palette.fonts.sm)
                            .line_height(gpui_kit::relative(1.45))
                            .font_weight(if selected {
                                gpui_kit::FontWeight::MEDIUM
                            } else {
                                gpui_kit::FontWeight::NORMAL
                            })
                            .text_color(palette.text_primary)
                            .child(opt.label.clone()),
                    )
                    .when(has_desc, |col| {
                        col.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .line_height(gpui_kit::relative(1.4))
                                .text_color(palette.text_muted)
                                .child(opt.description.clone()),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(3.5))
                    .pl_1()
                    .text_size(palette.fonts.micro)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(if selected {
                        palette.accent
                    } else {
                        palette.text_muted.opacity(0.55)
                    })
                    .child(format!("{}", idx + 1)),
            )
            .test_support();

        list = list.child(row);
    }

    list
}

#[allow(clippy::too_many_arguments)]
fn render_submitted_ask_user_row(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    multi_select: bool,
    custom_note: &str,
    participant: Option<&ParticipantTag>,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let selected_labels: Vec<&str> = options
        .iter()
        .filter(|opt| selected_ids.iter().any(|sel| sel == &opt.id))
        .map(|opt| opt.label.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let note_clean = custom_note.trim();
    let answer_summary = match (selected_labels.is_empty(), note_clean.is_empty()) {
        (false, false) => compact_one_line_text(&format!(
            "{} — {}",
            selected_labels.join(" · "),
            note_clean
        )),
        (false, true) => compact_one_line_text(&selected_labels.join(" · ")),
        (true, false) => compact_one_line_text(note_clean),
        (true, true) => compact_one_line_text(question),
    };
    let tooltip_full = if (!selected_labels.is_empty() || !note_clean.is_empty())
        && !question.trim().is_empty()
    {
        format!(
            "{}\n→ {}",
            compact_one_line_text(question),
            answer_summary
        )
    } else {
        answer_summary.clone()
    };

    let id_toggle = id.to_string();
    let st_toggle = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("ask-submitted-{id}").into()))
        .w_full()
        .min_w_0()
        .px_3()
        .py_1p5()
        .rounded_xl()
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_surface)
        .child(
            h_flex()
                .id(ElementId::Name(format!("ask-submitted-toggle-{id}").into()))
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .cursor_pointer()
                .rounded_md()
                .hover(|s| s.opacity(0.85))
                .on_click(move |_, _, cx| {
                    let cid = id_toggle.clone();
                    st_toggle.update(cx, |s, cx| {
                        if !s.store.expanded_submitted_ask_users.remove(&cid) {
                            s.store.expanded_submitted_ask_users.insert(cid);
                        }
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Check)
                                .size(palette.icon(13.0))
                                .text_color(palette.success),
                        )
                        .child(
                            inline_label(
                                tr(locale, "Answered", "已回答"),
                                palette.fonts.xs,
                                palette,
                            )
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_secondary),
                        )
                        .when_some(participant, |row, tag| {
                            row.child(crate::ui::room::render_participant_badge(
                                tag,
                                ElementId::Name(format!("ask-participant-{id}").into()),
                                true,
                                palette,
                            ))
                        })
                        .when(!expanded && !answer_summary.is_empty(), |row| {
                            let tip = SharedString::from(tooltip_full.clone());
                            row.child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .id(ElementId::Name(
                                        format!("ask-submitted-summary-{id}").into(),
                                    ))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tip.clone()).build(window, cx)
                                    })
                                    .child(
                                        inline_label(
                                            answer_summary.clone(),
                                            palette.fonts.xs,
                                            palette,
                                        )
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(palette.text_muted),
                                    ),
                            )
                        }),
                )
                .child(
                    Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(palette.controls.chevron_sz)
                    .text_color(palette.text_muted),
                )
                .test_support(),
        )
        .when(expanded, |card| {
            card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .mt_1p5()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap_2()
                    .child(
                        div()
                            .id(ElementId::Name(format!("ask-question-{id}").into()))
                            .w_full()
                            .min_w_0()
                            .text_size(palette.fonts.sm)
                            .line_height(gpui_kit::relative(1.45))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(question.to_owned())
                            .test_support(),
                    )
                    .when(!options.is_empty(), |col| {
                        col.child(render_ask_user_options_list(
                            app_state,
                            id,
                            options,
                            selected_ids,
                            multi_select,
                            true,
                            palette,
                        ))
                    })
                    .when(!note_clean.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .px_2p5()
                                .py_1p5()
                                .rounded(palette.controls.radius_md)
                                .bg(palette.bg_surface_elevated)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "{}: {}",
                                    tr(locale, "Note", "补充说明"),
                                    note_clean
                                )),
                        )
                    }),
            )
        })
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_ask_user_card(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    multi_select: bool,
    custom_note: &str,
    submitted: bool,
    participant: Option<&ParticipantTag>,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    render_ask_user_card_ex(
        app_state,
        id,
        question,
        options,
        selected_ids,
        multi_select,
        custom_note,
        submitted,
        participant,
        false,
        expanded,
        palette,
        locale,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_ask_user_card_ex(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    multi_select: bool,
    custom_note: &str,
    submitted: bool,
    participant: Option<&ParticipantTag>,
    docked: bool,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    if submitted && !docked {
        return render_submitted_ask_user_row(
            app_state,
            id,
            question,
            options,
            selected_ids,
            multi_select,
            custom_note,
            participant,
            expanded,
            palette,
            locale,
        );
    }

    let surface = if docked {
        v_flex().w_full().min_w_0().px_2().pt_3().pb_2().gap_2()
    } else {
        v_flex()
            .w_full()
            .min_w_0()
            .px_2()
            .py_3()
            .gap_2()
            .rounded_2xl()
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border_subtle)
    };

    surface
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .px_2()
                .gap_1p5()
                .when(participant.is_some() || submitted, |hdr| {
                    hdr.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .when_some(participant, |row, tag| {
                                row.child(crate::ui::room::render_participant_badge(
                                    tag,
                                    ElementId::Name(format!("ask-participant-{id}").into()),
                                    true,
                                    palette,
                                ))
                            })
                            .when(submitted, |this| {
                                this.child(
                                    div().flex_shrink_0().child(status_label(
                                        tr(locale, "Answered", "已回答"),
                                        palette.success,
                                        palette.success,
                                        palette,
                                    )),
                                )
                            }),
                    )
                })
                .child(
                    div()
                        .id(ElementId::Name(format!("ask-question-{id}").into()))
                        .w_full()
                        .min_w_0()
                        .text_size(palette.fonts.sm)
                        .line_height(gpui_kit::relative(1.45))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(question.to_owned())
                        .test_support(),
                ),
        )
        .when(!options.is_empty(), |col| {
            col.child(render_ask_user_options_list(
                app_state,
                id,
                options,
                selected_ids,
                multi_select,
                submitted,
                palette,
            ))
        })
        .when(!submitted && !docked, |this| {
            this.child(
                div()
                    .w_full()
                    .px_2()
                    .child(render_ask_user_footer(app_state, id, palette, locale)),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_plan_card(
    app_state: &Entity<AppState>,
    id: &str,
    title: &str,
    markdown: &str,
    steps: &[PlanStep],
    status: PlanStatus,
    max_image_w: f32,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let trimmed_md = {
        let mut lines = markdown.lines();
        if let Some(first) = lines.next() {
            let heading = first.trim_start_matches('#').trim();
            if first.trim_start().starts_with('#') && heading.eq_ignore_ascii_case(title.trim()) {
                lines.collect::<Vec<_>>().join("\n")
            } else {
                markdown.to_owned()
            }
        } else {
            markdown.to_owned()
        }
    };
    let segments = split_markdown_preserving_tables(trimmed_md.trim_start());
    let id_ok = id.to_string();
    let id_rev = id.to_string();
    let st_ok = app_state.clone();
    let st_rev = app_state.clone();

    interaction_surface(palette)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title.to_string()),
                )
                .child({
                    let (fg, dot) = match status {
                        PlanStatus::Pending => (palette.accent, palette.accent),
                        PlanStatus::Approved => (palette.success, palette.success),
                        PlanStatus::Implementing => (palette.status_running, palette.status_running),
                        PlanStatus::Rejected => (palette.text_muted, palette.text_muted),
                    };
                    div()
                        .flex_shrink_0()
                        .child(status_label(status.label_for(locale), fg, dot, palette))
                }),
        )
        .children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
            MarkdownSegment::Prose(chunk) => div()
                .w_full()
                .min_w_0()
                .child(render_selectable_markdown_chunk(
                    app_state,
                    &format!("plan-{id}-{idx}"),
                    chunk,
                    palette.fonts.sm,
                    palette.text_primary,
                    gpui_kit::relative(1.6),
                    palette,
                    locale,
                ))
                .into_any_element(),
            MarkdownSegment::CodeBlock { language, code } => render_treesitter_code_card(
                app_state,
                &format!("plan-{id}-{idx}"),
                &language,
                &code,
                highlighter,
                palette,
                locale,
            ),
            MarkdownSegment::Image { alt, src } => inline_image::render_inline_image_card(
                app_state,
                format!("plan-img-{id}-{idx}"),
                &alt,
                &src,
                None,
                max_image_w.min(520.0),
                340.0,
                palette,
                locale,
            ),
            MarkdownSegment::Table { .. } => div().into_any_element(),
        }))
        .when(!steps.is_empty(), |card| {
            card.child(
                v_flex()
                    .gap_1p5()
                    .pt_2p5()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .children(steps.iter().map(|step| {
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(if step.completed {
                                    LucideIcon::CircleCheck
                                } else {
                                    LucideIcon::Clock
                                })
                                .size(palette.icon(13.0))
                                .text_color(if step.completed {
                                    palette.success
                                } else {
                                    palette.text_muted
                                }),
                            )
                            .child(
                                inline_label(step.title.clone(), palette.fonts.xs, palette)
                                    .text_color(palette.text_primary),
                            )
                    })),
            )
        })
        .when(status == PlanStatus::Pending, |this| {
            this.child(
                interaction_footer()
                    .child(
                        action_button(
                            ElementId::Name(format!("plan-rev-{id}").into()),
                            tr(locale, "Revise", "要求修改"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_rev.clone();
                            st_rev.update(cx, |s, cx| {
                                s.store.resolve_plan(&cid, false);
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("plan-ok-{id}").into()),
                            tr(locale, "Implement plan", "执行方案"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Play))
                        .on_click(move |_, _, cx| {
                            let cid = id_ok.clone();
                            st_ok.update(cx, |s, cx| {
                                s.store.resolve_plan(&cid, true);
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
}

#[derive(gpui_kit::IntoElement)]
struct ErrorBannerCard {
    app_state: Entity<AppState>,
    id: String,
    error_kind: ErrorKind,
    title: String,
    detail: String,
    recoverable: bool,
    timeline_scroll_y: f32,
    locale: Locale,
    palette: DesktopPalette,
}

fn localize_error_banner_title(title: &str, locale: Locale) -> String {
    if locale != Locale::ZhCn {
        return title.to_owned();
    }
    match title.trim() {
        "Rate Limit Reached" | "Rate limit reached" => "已达到速率限制".to_owned(),
        "Provider API Key Required" | "Provider API key required" => {
            "需要配置供应商 API 密钥".to_owned()
        }
        "Context Limit Exceeded" | "Context limit exceeded" => "上下文长度超出限制".to_owned(),
        "Execution Timed Out" | "Execution timed out" => "执行超时".to_owned(),
        "Live Harness Execution Failed" | "Live harness execution failed" => {
            "执行失败".to_owned()
        }
        _ => title.to_owned(),
    }
}

impl gpui_kit::RenderOnce for ErrorBannerCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            app_state,
            id,
            error_kind,
            title,
            detail,
            recoverable,
            timeline_scroll_y,
            locale,
            palette,
        } = self;
        let state = window.use_keyed_state(
            ElementId::Name(format!("error-diagnostics-state-{id}").into()),
            cx,
            |_, _| false,
        );
        let open = *state.read(cx);
        let is_auth = error_kind == ErrorKind::AuthExpired;
        let badge = error_kind.badge_for(locale);
        let display_title = localize_error_banner_title(&title, locale);
        let base_headline = match error_kind {
            ErrorKind::RateLimit429 => {
                tr(locale, "Model rate limited; retry shortly", "模型暂时限流，稍后重试")
            }
            ErrorKind::ContextOverflow => tr(locale, "Context limit reached", "对话已达上下文上限"),
            ErrorKind::SandboxTimeout => tr(locale, "Execution timed out", "执行超时"),
            ErrorKind::AuthExpired => tr(locale, "Model credentials need attention", "模型凭证需要重新配置"),
            ErrorKind::ExecutionFailed => tr(locale, "Turn did not finish", "本轮未能完成"),
        };
        let headline = if title.starts_with('@')
            && let Some((member_prefix, _)) = title.split_once(" · ")
        {
            format!("{member_prefix} · {base_headline}")
        } else {
            base_headline.to_owned()
        };

        let id_dismiss = id.clone();
        let id_retry_dismiss = id.clone();
        let st_dismiss = app_state.clone();
        let st_retry = app_state.clone();
        let st_providers = app_state.clone();
        let st_selfcheck = app_state;
        let copied = format!("{title}\n{detail}");
        let dismiss_tip = t(locale, UiText::ActionDismiss);

        v_flex()
            .w_full()
            .min_w_0()
            .py_1()
            .gap_1p5()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::CircleAlert)
                                    .size(palette.icon(13.5))
                                    .text_color(palette.danger.opacity(0.85)),
                            )
                            .child(
                                inline_label(headline, palette.fonts.sm, &palette)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(format!("err-details-{id}").into()))
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_0p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .text_color(palette.text_muted)
                                    .hover(|s| {
                                        s.bg(palette.bg_row_hover.opacity(0.65))
                                            .text_color(palette.text_primary)
                                    })
                                    .on_click(move |_, window, cx| {
                                        state.update(cx, |open, _| *open = !*open);
                                        window.refresh();
                                    })
                                    .child(inline_label(
                                        if open {
                                            tr(locale, "Hide", "收起")
                                        } else {
                                            tr(locale, "Details", "详情")
                                        },
                                        palette.fonts.xs,
                                        &palette,
                                    ))
                                    .child(
                                        Icon::new(if open {
                                            LucideIcon::ChevronUp
                                        } else {
                                            LucideIcon::ChevronDown
                                        })
                                        .size(palette.icon(11.0))
                                        .text_color(palette.text_muted.opacity(0.75)),
                                    )
                                    .test_support(),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(is_auth, |row| {
                                row.child(
                                    h_flex()
                                        .id(ElementId::Name(format!("err-providers-{id}").into()))
                                        .cursor_pointer()
                                        .items_center()
                                        .gap_1()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_md()
                                        .text_color(palette.accent)
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .on_click(move |_, _, cx| {
                                            st_providers.update(cx, |s, cx| {
                                                s.store.resources_tab = ResourcesTab::Providers;
                                                s.store.navigate_to_settings_tab(
                                                    crate::state::SettingsTab::ModelProviders,
                                                    timeline_scroll_y,
                                                    false,
                                                );
                                                s.store.add_provider_open = true;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            inline_label(
                                                t(locale, UiText::ActionAddApiKey),
                                                palette.fonts.xs,
                                                &palette,
                                            )
                                            .font_weight(gpui_kit::FontWeight::MEDIUM),
                                        )
                                        .test_support(),
                                )
                            })
                            .when(recoverable, |row| {
                                row.child(
                                    h_flex()
                                        .id(ElementId::Name(format!("err-retry-{id}").into()))
                                        .cursor_pointer()
                                        .items_center()
                                        .gap_1()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_md()
                                        .text_color(palette.text_primary)
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .on_click(move |_, _, cx| {
                                            let bid = id_retry_dismiss.clone();
                                            st_retry.update(cx, |s, cx| {
                                                s.retry_failed_turn_and_stream(&bid, cx);
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::RefreshCw)
                                                .size(palette.icon(11.5))
                                                .text_color(palette.text_secondary),
                                        )
                                        .child(
                                            inline_label(
                                                t(locale, UiText::ActionRetry),
                                                palette.fonts.xs,
                                                &palette,
                                            )
                                            .font_weight(gpui_kit::FontWeight::MEDIUM),
                                        )
                                        .test_support(),
                                )
                            })
                            .child(
                                h_flex()
                                    .id(ElementId::Name(format!("err-selfcheck-{id}").into()))
                                    .cursor_pointer()
                                    .items_center()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .text_color(palette.text_muted)
                                    .hover(|s| {
                                        s.bg(palette.bg_row_hover)
                                            .text_color(palette.text_primary)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_selfcheck.update(cx, |s, cx| {
                                            s.store.navigate_to_settings_tab(
                                                SettingsTab::Environment,
                                                timeline_scroll_y,
                                                false,
                                            );
                                            s.refresh_env_self_check(cx);
                                            cx.notify();
                                        });
                                    })
                                    .child(inline_label(
                                        tr(locale, "Check", "自检"),
                                        palette.fonts.xs,
                                        &palette,
                                    ))
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id(ElementId::Name(format!("err-dismiss-{id}").into()))
                                    .cursor_pointer()
                                    .size(px(22.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .text_color(palette.text_muted)
                                    .hover(|s| {
                                        s.bg(palette.bg_row_hover)
                                            .text_color(palette.text_primary)
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(dismiss_tip).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        let bid = id_dismiss.clone();
                                        st_dismiss.update(cx, |s, cx| {
                                            s.store.dismiss_error_banner(&bid);
                                            cx.notify();
                                        });
                                    })
                                    .child(Icon::new(LucideIcon::X).size(palette.icon(12.0)))
                                    .test_support(),
                            ),
                    ),
            )
            .when(open, |this| {
                this.child(
                    v_flex()
                        .id(ElementId::Name(format!("err-diagnostics-{id}").into()))
                        .w_full()
                        .min_w_0()
                        .ml(px(8.0))
                        .pl_3()
                        .py_1()
                        .border_l_1()
                        .border_color(palette.border_subtle)
                        .gap_1p5()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(format!("{badge} · {display_title}")),
                                )
                                .child(
                                    crate::ui::controls::QuietCopyButton::new(
                                        format!("err-copy-{id}"),
                                        t(locale, UiText::ActionCopy),
                                        copied,
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        &palette,
                                    ),
                                ),
                        )
                        .child(
                            BaseTextView::markdown(
                                ElementId::Name(format!("err-sel-{id}").into()),
                                detail,
                            )
                            .selectable(true)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary),
                        )
                        .test_support(),
                )
            })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_error_banner(
    app_state: &Entity<AppState>,
    id: &str,
    error_kind: ErrorKind,
    title: &str,
    detail: &str,
    recoverable: bool,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    ErrorBannerCard {
        app_state: app_state.clone(),
        id: id.to_string(),
        error_kind,
        title: title.to_string(),
        detail: detail.to_string(),
        recoverable,
        timeline_scroll_y,
        locale,
        palette: *palette,
    }
}

/// Independent timeline projection card for an authoritative runtime `CompactionCheckpoint`.
/// Original messages remain untouched above; clicking toggles visibility of the compaction summary.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_context_compaction_card(
    app_state: &Entity<AppState>,
    id: &str,
    checkpoint_event_id: &str,
    summary: &str,
    before_messages: usize,
    after_messages: usize,
    before_estimated_tokens: Option<u64>,
    after_estimated_tokens: Option<u64>,
    timestamp: &str,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let toggle_id = id.to_owned();
    let st_toggle = app_state.clone();
    let short_ckpt: String = checkpoint_event_id.chars().take(12).collect();
    let token_delta = match (before_estimated_tokens, after_estimated_tokens) {
        (Some(b), Some(a)) => format!(
            " · {:.1}k → {:.1}k",
            b as f64 / 1000.0,
            a as f64 / 1000.0
        ),
        _ => String::new(),
    };
    let meta = match locale {
        Locale::ZhCn => {
            if before_messages > 0 || after_messages > 0 {
                format!("{before_messages} → {after_messages} 条{token_delta}")
            } else if !token_delta.is_empty() {
                token_delta.trim_start_matches(" · ").to_owned()
            } else {
                String::new()
            }
        }
        Locale::EnUs => {
            if before_messages > 0 || after_messages > 0 {
                format!("{before_messages} → {after_messages} msgs{token_delta}")
            } else if !token_delta.is_empty() {
                token_delta.trim_start_matches(" · ").to_owned()
            } else {
                String::new()
            }
        }
    };
    let ckpt_tooltip = match locale {
        Locale::ZhCn => format!("检查点 {short_ckpt}"),
        Locale::EnUs => format!("Checkpoint {short_ckpt}"),
    };

    h_flex()
        .id(ElementId::Name(format!("compaction-card-{id}").into()))
        .w_full()
        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
        .overflow_hidden()
        .child(div().w(px(3.0)).flex_shrink_0().bg(palette.accent))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("compaction-toggle-{id}").into()))
                        .cursor_pointer()
                        .px_3p5()
                        .py_2p5()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.65)))
                        .tooltip(move |window, cx| {
                            Tooltip::new(ckpt_tooltip.clone()).build(window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let cid = toggle_id.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_compaction_card_expanded(&cid);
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
                                    Icon::new(LucideIcon::Minimize2)
                                        .size(palette.icon(13.5))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    inline_label(
                                        tr(locale, "Context Compaction", "上下文压缩"),
                                        palette.fonts.xs,
                                        palette,
                                    )
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary),
                                )
                                .when(!meta.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(meta),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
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
                    col.child(
                        v_flex()
                            .id(ElementId::Name(format!("compaction-body-{id}").into()))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_code)
                            .px_3p5()
                            .py_2p5()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(summary.to_owned()),
                            )
                            .test_support(),
                    )
                }),
        )
        .test_support()
}

