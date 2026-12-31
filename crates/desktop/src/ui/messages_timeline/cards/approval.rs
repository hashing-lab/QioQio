use super::*;

pub(crate) fn localize_approval_reason(reason: &str, locale: Locale) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("Read access outside workspace:") {
        return match locale {
            Locale::ZhCn => {
                "请求只读访问工作区外路径，请确认是否允许（可选择仅允许本次、本会话允许此目录，或当前会话永远允许读取）。"
                    .to_owned()
            }
            Locale::EnUs => {
                "Requests read-only access outside the workspace. Allow once, allow this directory for this session, or always allow external reads for this session."
                    .to_owned()
            }
        };
    }
    if locale == Locale::ZhCn {
        if let Some(rest) = trimmed.strip_prefix("Sandbox HIGH-RISK escalation:") {
            return format!("沙箱高风险提权确认：{rest}");
        }
        if let Some(rest) = trimmed.strip_prefix("Sandbox guard escalation:") {
            return format!("沙箱边界确认：{rest}");
        }
        if trimmed.starts_with("SECOND CONFIRMATION") {
            return format!("二次确认（高风险授权）：{trimmed}");
        }
    }
    trimmed.to_owned()
}

fn compact_one_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(clippy::too_many_arguments)]
fn render_resolved_approval_row(
    app_state: &Entity<AppState>,
    id: &str,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    decision: ApprovalDecision,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let is_denied = matches!(decision, ApprovalDecision::Deny);
    let status_icon = if is_denied {
        LucideIcon::X
    } else {
        LucideIcon::Check
    };
    let status_color = if is_denied {
        palette.danger
    } else {
        palette.success
    };
    let label_color = if is_denied {
        palette.danger
    } else {
        palette.text_secondary
    };

    let localized_reason = localize_approval_reason(reason, locale);
    let target_trim = target.trim();
    let preview_trim = preview.trim();
    let reason_trim = localized_reason.trim();
    let has_target = !target_trim.is_empty();
    let has_preview = !preview_trim.is_empty() && preview_trim != target_trim;
    let has_reason = !reason_trim.is_empty() && reason_trim != target_trim;
    let has_details = has_target || has_preview || has_reason;

    let summary_source = if has_target {
        Some((target_trim, true))
    } else if has_preview {
        Some((preview_trim, false))
    } else if has_reason {
        Some((reason_trim, false))
    } else {
        None
    };
    let summary_text = summary_source.map(|(raw, is_mono)| (compact_one_line(raw), is_mono));

    let id_toggle = id.to_string();
    let st_toggle = app_state.clone();

    v_flex()
        .id(ElementId::Name(format!("appr-resolved-{id}").into()))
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
                .id(ElementId::Name(format!("appr-resolved-toggle-{id}").into()))
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .when(has_details, |row| {
                    row.cursor_pointer()
                        .rounded_md()
                        .hover(|s| s.opacity(0.85))
                        .on_click(move |_, _, cx| {
                            let cid = id_toggle.clone();
                            st_toggle.update(cx, |s, cx| {
                                if !s.store.expanded_resolved_approvals.remove(&cid) {
                                    s.store.expanded_resolved_approvals.insert(cid);
                                }
                                cx.notify();
                            });
                        })
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(status_icon)
                                .size(palette.icon(13.0))
                                .text_color(status_color),
                        )
                        .child(
                            inline_label(decision.label_for(locale), palette.fonts.xs, palette)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(label_color),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(palette.bg_surface_elevated)
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(tool_name.to_string()),
                        )
                        .when(!expanded, |row| {
                            row.when_some(summary_text, |row, (text, is_mono)| {
                                let tooltip_text = SharedString::from(text.clone());
                                row.child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .id(ElementId::Name(
                                            format!("appr-resolved-summary-{id}").into(),
                                        ))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tooltip_text.clone()).build(window, cx)
                                        })
                                        .child(
                                            inline_label(text, palette.fonts.xs, palette)
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .when(is_mono, |el| {
                                                    el.font_family(palette.mono_font_family)
                                                })
                                                .text_color(palette.text_muted),
                                        ),
                                )
                            })
                        }),
                )
                .when(has_details, |row| {
                    row.child(
                        Icon::new(if expanded {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(palette.controls.chevron_sz)
                        .text_color(palette.text_muted),
                    )
                })
                .test_support(),
        )
        .when(expanded && has_details, |card| {
            card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .mt_1p5()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap_1p5()
                    .when(has_target, |body| {
                        body.child(
                            div()
                                .id(ElementId::Name(format!("appr-target-{id}").into()))
                                .w_full()
                                .min_w_0()
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(palette.bg_terminal)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(target.to_string())
                                .test_support(),
                        )
                    })
                    .when(has_preview, |body| {
                        body.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(preview.to_string()),
                        )
                    })
                    .when(has_reason, |body| {
                        body.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(palette.fonts.micro)
                                .line_height(gpui_kit::relative(1.45))
                                .text_color(palette.text_muted)
                                .child(localized_reason.clone()),
                        )
                    }),
            )
        })
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::messages_timeline) fn render_approval_card_footer(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    allow_session: bool,
    allow_session_all: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> gpui_kit::Div {
    let is_high = tier == ApprovalTier::HighRisk;
    let id_once = id.to_string();
    let id_sess = id.to_string();
    let id_sess_all = id.to_string();
    let id_full_access = id.to_string();
    let id_deny = id.to_string();
    let st_once = app_state.clone();
    let st_sess = app_state.clone();
    let st_sess_all = app_state.clone();
    let st_full_access = app_state.clone();
    let st_deny = app_state.clone();

    interaction_footer()
        .child(if is_high {
            action_button(
                ElementId::Name(format!("appr-deny-{id}").into()),
                tr(locale, "Deny (Safe default)", "拒绝（安全默认）"),
                ControlTone::Secondary,
                ControlSize::Compact,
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
                ControlSize::Compact,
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
        .when(is_high, |row| {
            let id_full_high = id_full_access.clone();
            let st_full_high = st_full_access.clone();
            row.child(
                action_button(
                    ElementId::Name(format!("appr-full-access-{id}").into()),
                    tr(locale, "No Approvals", "完全免审批"),
                    ControlTone::Secondary,
                    ControlSize::Compact,
                    palette,
                )
                .tooltip(tr(
                    locale,
                    "Allow now and switch this thread to Full Access — bypass all future approval prompts",
                    "允许本次并将当前会话切换为「完全访问」模式，后续所有操作（含高风险）均免审批",
                ))
                .on_click(move |_, _, cx| {
                    let cid = id_full_high.clone();
                    st_full_high.update(cx, |s, cx| {
                        s.store
                            .resolve_approval(&cid, ApprovalDecision::AllowFullAccess);
                        cx.notify();
                    });
                }),
            )
        })
        .child(if is_high {
            action_button(
                ElementId::Name(format!("appr-once-{id}").into()),
                tr(locale, "Confirm High-Risk Allow", "确认允许高风险操作"),
                ControlTone::Danger,
                ControlSize::Compact,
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
                ControlSize::Compact,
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
        .when(!is_high && allow_session, |row| {
            row.child(
                action_button(
                    ElementId::Name(format!("appr-sess-{id}").into()),
                    if allow_session_all {
                        tr(locale, "Allow Dir (Session)", "本会话允许此目录")
                    } else {
                        tr(locale, "Allow for Session", "本会话均允许")
                    },
                    ControlTone::Secondary,
                    ControlSize::Compact,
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
        })
        .when(!is_high && allow_session_all, |row| {
            row.child(
                action_button(
                    ElementId::Name(format!("appr-sess-all-{id}").into()),
                    tr(
                        locale,
                        "Always Allow Reads (Session)",
                        "当前会话永远允许读取",
                    ),
                    ControlTone::Secondary,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    let cid = id_sess_all.clone();
                    st_sess_all.update(cx, |s, cx| {
                        s.store
                            .resolve_approval(&cid, ApprovalDecision::AllowSessionAll);
                        cx.notify();
                    });
                }),
            )
        })
        .when(!is_high, |row| {
            row.child(
                action_button(
                    ElementId::Name(format!("appr-full-access-{id}").into()),
                    tr(locale, "No Approvals", "完全免审批"),
                    ControlTone::Secondary,
                    ControlSize::Compact,
                    palette,
                )
                .tooltip(tr(
                    locale,
                    "Allow now and switch this thread to Full Access — bypass all future approval prompts",
                    "允许本次并将当前会话切换为「完全访问」模式，后续所有操作（含高风险）均免审批",
                ))
                .on_click(move |_, _, cx| {
                    let cid = id_full_access.clone();
                    st_full_access.update(cx, |s, cx| {
                        s.store
                            .resolve_approval(&cid, ApprovalDecision::AllowFullAccess);
                        cx.notify();
                    });
                }),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::messages_timeline) fn render_approval_card(
    app_state: &Entity<AppState>,
    id: &str,
    tier: ApprovalTier,
    tool_name: &str,
    target: &str,
    preview: &str,
    reason: &str,
    resolution: Option<ApprovalDecision>,
    allow_session: bool,
    allow_session_all: bool,
    docked: bool,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    if let Some(dec) = resolution
        && !docked
    {
        return render_resolved_approval_row(
            app_state, id, tool_name, target, preview, reason, dec, expanded, palette, locale,
        );
    }

    let is_high = tier == ApprovalTier::HighRisk;
    let is_external_read = reason.starts_with("Read access outside workspace:");
    let localized_reason = localize_approval_reason(reason, locale);
    let accent = if is_high { palette.danger } else { palette.warning };
    let soft = if is_high {
        palette.danger_soft
    } else {
        palette.warning_soft
    };

    let surface = if docked {
        interaction_body()
    } else {
        interaction_surface(palette)
    };

    surface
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
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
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
                                } else if is_external_read {
                                    tr(
                                        locale,
                                        "External Read Access Approval",
                                        "允许读取工作区外文件",
                                    )
                                } else {
                                    tr(locale, "Approval Required", "需要审批")
                                },
                                palette.fonts.sm,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(soft)
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(accent)
                                .child(tool_name.to_string()),
                        ),
                )
                .when_some(resolution, |this, dec| {
                    let dot_color = match dec {
                        ApprovalDecision::Deny => palette.danger,
                        ApprovalDecision::AllowOnce
                        | ApprovalDecision::AllowSession
                        | ApprovalDecision::AllowSessionAll
                        | ApprovalDecision::AllowFullAccess => palette.success,
                    };
                    this.child(
                        div().flex_shrink_0().child(status_label(
                            dec.label_for(locale),
                            palette.text_secondary,
                            dot_color,
                            palette,
                        )),
                    )
                }),
        )
        .when(!target.trim().is_empty(), |card| {
            card.child(
                div()
                    .id(ElementId::Name(format!("appr-target-{id}").into()))
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(palette.bg_terminal)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.xs)
                    .line_height(gpui_kit::relative(1.45))
                    .text_color(palette.text_primary)
                    .child(target.to_string())
                    .test_support(),
            )
        })
        .when(
            !preview.trim().is_empty() && preview.trim() != target.trim(),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(palette.fonts.xs)
                        .line_height(gpui_kit::relative(1.45))
                        .text_color(palette.text_secondary)
                        .child(preview.to_string()),
                )
            },
        )
        .when(
            !localized_reason.trim().is_empty() && localized_reason.trim() != target.trim(),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(palette.fonts.xs)
                        .line_height(gpui_kit::relative(1.45))
                        .text_color(palette.text_muted)
                        .child(localized_reason),
                )
            },
        )
        .when(resolution.is_none() && !docked, |this| {
            this.child(render_approval_card_footer(
                app_state,
                id,
                tier,
                allow_session,
                allow_session_all,
                palette,
                locale,
            ))
        })
        .into_any_element()
}
