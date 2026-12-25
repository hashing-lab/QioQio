use super::*;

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
    docked: bool,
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

    let surface = if docked {
        interaction_body()
    } else {
        interaction_surface(palette)
    };

    surface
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
                            .text_color(palette.text_primary),
                        )
                        .child(
                            div()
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
                        .text_color(palette.text_secondary)
                        .child(preview.to_string()),
                )
            },
        )
        .when(
            !reason.trim().is_empty() && reason.trim() != target.trim(),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(reason.to_string()),
                )
            },
        )
        .when(resolution.is_none(), |this| {
            this.child(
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
                    .when(!is_high && !id.starts_with("local-hitl-"), |row| {
                        row.child(
                            action_button(
                                ElementId::Name(format!("appr-sess-{id}").into()),
                                tr(locale, "Allow for Session", "本会话均允许"),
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
                    }),
            )
        })
}
