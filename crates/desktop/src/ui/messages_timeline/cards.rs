use super::*;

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

    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .py_1()
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded_full()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    inline_label(
                        match locale {
                            Locale::EnUs => format!("Checkpoint #{turn_index}"),
                            Locale::ZhCn => format!("检查点 #{turn_index}"),
                        },
                        palette.fs(11.0),
                        palette,
                    )
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.text_secondary),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(LucideIcon::FileDiff)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            inline_label(
                                {
                                    let clean_sum = summary.trim();
                                    let files_lbl = match locale {
                                        Locale::EnUs => format!("{files_changed} files"),
                                        Locale::ZhCn => format!("{files_changed} 个文件"),
                                    };
                                    if clean_sum.is_empty()
                                        || clean_sum.starts_with("Auto-checkpoint before turn")
                                    {
                                        files_lbl
                                    } else {
                                        format!("{files_lbl} · {clean_sum}")
                                    }
                                },
                                palette.fonts.micro,
                                palette,
                            )
                            .text_color(palette.text_muted),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .text_size(palette.fs(11.0))
                        .child(
                            div()
                                .text_color(palette.diff_add_fg)
                                .child(format!("+{added}")),
                        )
                        .child(
                            div()
                                .text_color(palette.diff_del_fg)
                                .child(format!("-{removed}")),
                        ),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("cp-diff-{id}").into()),
                        t(locale, UiText::HeaderDiff),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_diff.update(cx, |s, cx| {
                            s.store.diff_scope = DiffScope::Checkpoint(turn_index);
                            s.store.right_dock_open = true;
                            s.store.right_dock_tab = RightDockTab::Diff;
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
        )
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_approval_card(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    resolution: Option<ApprovalDecision>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let is_high = tier == ApprovalTier::HighRisk;
    let accent = if is_high { palette.danger } else { palette.warning };
    let soft = if is_high {
        palette.danger_soft
    } else {
        palette.warning_soft
    };

    let id_once = id.to_string();
    let id_sess = id.to_string();
    let id_deny = id.to_string();
    let st_once = app_state.clone();
    let st_sess = app_state.clone();
    let st_deny = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_2p5()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(accent)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if is_high {
                                LucideIcon::ShieldAlert
                            } else {
                                LucideIcon::TriangleAlert
                            })
                            .size(palette.icon(15.0))
                            .text_color(accent),
                        )
                        .child(
                            inline_label(
                                if is_high {
                                    tr(
                                        locale,
                                        "High-Risk Action Approval Required",
                                        "高风险操作需要人工审批",
                                    )
                                } else {
                                    tr(locale, "Approval Required", "需要审批")
                                },
                                palette.fonts.sm,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(accent),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(soft)
                                .text_size(palette.fs(11.0))
                                .text_color(accent)
                                .child(tool_name.to_string()),
                        ),
                )
                .when_some(resolution, |this, dec| {
                    this.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(palette.bg_surface_elevated)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(dec.label_for(locale)),
                    )
                }),
        )
        .child(
            div()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(palette.bg_code)
                .border_1()
                .border_color(palette.border)
                .text_size(palette.fonts.xs)
                .text_color(palette.text_primary)
                .child(target.to_string()),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_secondary)
                .child(preview.to_string()),
        )
        .child(
            div()
                .text_size(palette.fs(11.0))
                .text_color(palette.text_muted)
                .child(reason.to_string()),
        )
        .when(resolution.is_none(), |this| {
            this.child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(if is_high {
                        action_button(
                            ElementId::Name(format!("appr-deny-{id}").into()),
                            tr(locale, "Deny (Safe default)", "拒绝（安全默认）"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_deny.clone();
                            st_deny.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                cx.notify();
                            });
                        })
                    } else {
                        action_button(
                            ElementId::Name(format!("appr-deny-{id}").into()),
                            tr(locale, "Deny", "拒绝"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_deny.clone();
                            st_deny.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::Deny);
                                cx.notify();
                            });
                        })
                    })
                    .child(if is_high {
                        action_button(
                            ElementId::Name(format!("appr-once-{id}").into()),
                            tr(locale, "Confirm High-Risk Allow", "确认允许高风险操作"),
                            ControlTone::Danger,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_once.clone();
                            st_once.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::AllowOnce);
                                cx.notify();
                            });
                        })
                    } else {
                        action_button(
                            ElementId::Name(format!("appr-once-{id}").into()),
                            tr(locale, "Allow Once", "仅允许本次"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let cid = id_once.clone();
                            st_once.update(cx, |s, cx| {
                                s.store.resolve_approval(&cid, ApprovalDecision::AllowOnce);
                                cx.notify();
                            });
                        })
                    })
                    .when(!is_high, |row| {
                        row.child(
                            action_button(
                                ElementId::Name(format!("appr-sess-{id}").into()),
                                tr(locale, "Allow for Session", "本会话均允许"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let cid = id_sess.clone();
                                st_sess.update(cx, |s, cx| {
                                    s.store
                                        .resolve_approval(&cid, ApprovalDecision::AllowSession);
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_ask_user_card(
    app_state: &Entity<AppState>,
    id: &str,
    question: &str,
    options: &[QuestionOption],
    selected_ids: &[String],
    submitted: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let cid_sub = id.to_string();
    let st_sub = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_focus)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Clarifying Question", "需要确认的问题")),
                )
                .when(submitted, |this| {
                    this.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(palette.success_soft)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.success)
                            .child(tr(locale, "Answered", "已提交")),
                    )
                }),
        )
        .child(
            div()
                .text_size(palette.fonts.sm)
                .text_color(palette.text_secondary)
                .child(question.to_string()),
        )
        .child(v_flex().gap_1p5().children(options.iter().map(|opt| {
            let selected = selected_ids.iter().any(|s| s == &opt.id);
            let cid = id.to_string();
            let oid = opt.id.clone();
            let st = app_state.clone();

            h_flex()
                .id(ElementId::Name(format!("ask-{id}-{}", opt.id).into()))
                .cursor_pointer()
                .p_2p5()
                .gap_2p5()
                .items_start()
                .rounded_xl()
                .bg(if selected {
                    palette.bg_row_active
                } else {
                    palette.bg_canvas
                })
                .border_1()
                .border_color(if selected {
                    palette.accent
                } else {
                    palette.border
                })
                .on_click(move |_, _, cx| {
                    let c = cid.clone();
                    let o = oid.clone();
                    st.update(cx, |s, cx| {
                        s.store.toggle_ask_user_option(&c, &o);
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .mt_0p5()
                        .size(px(14.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if selected {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .bg(if selected {
                            palette.accent
                        } else {
                            gpui_kit::transparent_black()
                        }),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(opt.label.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(opt.description.clone()),
                        ),
                )
        })))
        .when(!submitted, |this| {
            this.child(
                h_flex().justify_end().child(
                    action_button(
                        ElementId::Name(format!("ask-submit-{id}").into()),
                        tr(locale, "Submit Answer", "提交回答"),
                        ControlTone::Primary,
                        ControlSize::Default,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let c = cid_sub.clone();
                        st_sub.update(cx, |s, cx| {
                            s.store.submit_ask_user(&c);
                            cx.notify();
                        });
                    }),
                ),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_plan_card(
    app_state: &Entity<AppState>,
    id: &str,
    title: &str,
    markdown: &str,
    steps: &[PlanStep],
    status: PlanStatus,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let segments = split_markdown_preserving_tables(markdown);
    let id_ok = id.to_string();
    let id_rev = id.to_string();
    let st_ok = app_state.clone();
    let st_rev = app_state.clone();

    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_focus)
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
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(palette.accent_soft)
                        .text_size(palette.fs(11.0))
                        .text_color(palette.accent)
                        .child(status.label_for(locale)),
                ),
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
            MarkdownSegment::Table { .. } => div().into_any_element(),
        }))
        .child(
            v_flex()
                .gap_1()
                .p_3()
                .rounded_xl()
                .bg(palette.bg_canvas)
                .border_1()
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
        .when(status == PlanStatus::Pending, |this| {
            this.child(
                h_flex()
                    .gap_2()
                    .justify_end()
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
                            tr(locale, "Implement Plan", "执行方案"),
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
struct ErrorDiagnostics {
    id: String,
    title: String,
    detail: String,
    badge: &'static str,
    locale: Locale,
    palette: DesktopPalette,
}

impl gpui_kit::RenderOnce for ErrorDiagnostics {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, title, detail, badge, locale, palette } = self;
        let state = window.use_keyed_state(
            ElementId::Name(format!("error-diagnostics-state-{id}").into()),
            cx,
            |_, _| false,
        );
        let open = *state.read(cx);
        let copied = format!("{title}\n{detail}");
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                action_button(
                    ElementId::Name(format!("err-details-{id}").into()),
                    if open {
                        tr(locale, "Hide diagnostics", "收起诊断详情")
                    } else {
                        tr(locale, "Show diagnostics", "查看诊断详情")
                    },
                    ControlTone::Ghost,
                    ControlSize::Compact,
                    &palette,
                )
                .icon(Icon::new(if open { LucideIcon::ChevronUp } else { LucideIcon::ChevronDown }))
                .on_click(move |_, window, cx| {
                    state.update(cx, |open, _| *open = !*open);
                    window.refresh();
                }),
            )
            .when(open, |this| {
                this.child(
                    v_flex()
                        .id(ElementId::Name(format!("err-diagnostics-{id}").into()))
                        .gap_2()
                        .w_full()
                        .min_w_0()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .child(div().min_w_0().text_size(palette.fonts.xs).child(format!("{badge} · {title}")))
                                .child(
                                    action_button(
                                        ElementId::Name(format!("err-copy-{id}").into()),
                                        t(locale, UiText::ActionCopy),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Copy))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                                    }),
                                ),
                        )
                        .child(
                            BaseTextView::markdown(
                                ElementId::Name(format!("err-sel-{id}").into()),
                                detail,
                            )
                            .selectable(true)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_primary),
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
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let id_dismiss = id.to_string();
    let id_retry_dismiss = id.to_string();
    let st_dismiss = app_state.clone();
    let st_retry = app_state.clone();
    let st_providers = app_state.clone();
    let st_selfcheck = app_state.clone();
    let is_auth = error_kind == ErrorKind::AuthExpired;
    let (headline, guidance) = match error_kind {
        ErrorKind::RateLimit429 => (
            tr(locale, "Model rate limited", "模型暂时限流"),
            tr(locale, "Wait a moment before retrying.", "稍等片刻后再试。"),
        ),
        ErrorKind::ContextOverflow => (
            tr(locale, "Conversation is too long", "会话超出上下文上限"),
            tr(locale, "Shorten the prompt or continue in a new conversation.", "缩短提示，或在新对话中继续。"),
        ),
        ErrorKind::SandboxTimeout => (
            tr(locale, "Execution timed out", "执行超时"),
            tr(locale, "Check the run environment if this keeps happening.", "如果反复超时，请检查运行环境。"),
        ),
        ErrorKind::AuthExpired => (
            tr(locale, "Model connection needs attention", "模型连接需要重新配置"),
            tr(locale, "Check the provider credentials before retrying.", "检查供应商凭证后再重试。"),
        ),
        ErrorKind::ExecutionFailed => (
            tr(locale, "The turn could not finish", "本轮未能完成"),
            tr(locale, "Check the environment or open diagnostics.", "可以先自检，或查看诊断详情。"),
        ),
    };

    v_flex()
        .w_full()
        .p_4()
        .gap_2()
        .rounded_2xl()
        .bg(palette.danger_soft)
        .border_1()
        .border_color(palette.danger)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(LucideIcon::CircleAlert)
                        .size(palette.icon(15.0))
                        .text_color(palette.danger),
                )
                .child(
                    inline_label(headline, palette.fonts.sm, palette)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.danger),
                ),
        )
        .child(div().text_size(palette.fonts.xs).text_color(palette.text_primary).child(guidance))
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .when(is_auth, |row| {
                    row.child(
                        action_button(
                            ElementId::Name(format!("err-providers-{id}").into()),
                            t(locale, UiText::ActionAddApiKey),
                            ControlTone::Primary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::KeyRound))
                        .on_click(move |_, _, cx| {
                            st_providers.update(cx, |s, cx| {
                                s.store.resources_tab = ResourcesTab::Providers;
                                s.store.navigate_to_settings_tab(
                                    crate::state::SettingsTab::ModelProviders,
                                    0.0,
                                    false,
                                );
                                s.store.add_provider_open = true;
                                cx.notify();
                            });
                        }),
                    )
                })
                .when(recoverable, |row| {
                    row.child(
                        action_button(
                            ElementId::Name(format!("err-retry-{id}").into()),
                            t(locale, UiText::ActionRetry),
                            if is_auth { ControlTone::Secondary } else { ControlTone::Primary },
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::RefreshCw))
                        .on_click(move |_, _, cx| {
                            let bid = id_retry_dismiss.clone();
                            st_retry.update(cx, |s, cx| {
                                if let Some(last_prompt) = s.store.last_user_prompt() {
                                    s.store.dismiss_error_banner(&bid);
                                    s.submit_prompt_and_stream(last_prompt, cx);
                                } else {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "No previous prompt to retry", "没有可重试的上一条提示词"),
                                        None,
                                    );
                                    cx.notify();
                                }
                            });
                        }),
                    )
                })
                .child(
                    action_button(
                        ElementId::Name(format!("err-selfcheck-{id}").into()),
                        t(locale, UiText::ActionSelfCheck),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::ShieldAlert))
                    .on_click(move |_, _, cx| {
                        st_selfcheck.update(cx, |s, cx| {
                            s.store.primary_mode = PrimaryMode::Settings;
                            s.store.settings_tab = SettingsTab::Environment;
                            s.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("err-dismiss-{id}").into()),
                        t(locale, UiText::ActionDismiss),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let bid = id_dismiss.clone();
                        st_dismiss.update(cx, |s, cx| {
                            s.store.dismiss_error_banner(&bid);
                            cx.notify();
                        });
                    }),
                ),
        )
        .child(ErrorDiagnostics {
            id: id.to_string(),
            title: title.to_string(),
            detail: detail.to_string(),
            badge: error_kind.badge_for(locale),
            locale,
            palette: *palette,
        })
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
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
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

