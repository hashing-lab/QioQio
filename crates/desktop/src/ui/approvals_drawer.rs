use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{ApprovalDecision, ApprovalTier};
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::T3Palette;

/// Flat, non-blocking right Approvals Drawer uniting Harness Tool HITL and Gateway Capability
/// approvals while strictly preserving their distinct scope, TTL, and execution semantics.
///
/// Anti-AI UI: flat layout with hairline separators, plain icons + text (no capsules/nested cards),
/// standard rectangular desktop buttons, and restrained Danger styling.
pub fn render_approvals_drawer(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let radii = window_corner_radii(window, cx);
    let store = &app_state.read(cx).store;
    let harness_items = store.pending_harness_approvals();
    let gateway_items = store.live_gateway_approvals.clone();
    let confirm_id = store.high_risk_confirm_id.clone();
    let total = harness_items.len() + gateway_items.len();

    let st_close = app_state.clone();
    let st_history = app_state.clone();

    v_flex()
        .w(px(360.0))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(palette.bg_sidebar)
        .rounded_br(radii.bottom_right)
        .border_l_1()
        .border_color(palette.border_subtle)
        // Header
        .child(
            h_flex()
                .h(px(48.0))
                .px_4()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fs(13.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("Approvals"),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_muted)
                                .child(format!("{total} pending")),
                        ),
                )
                .child(
                    Button::new("appr-drawer-close")
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::X))
                        .on_click(move |_, _, cx| {
                            st_close.update(cx, |s, cx| {
                                s.store.approvals_drawer_open = false;
                                cx.notify();
                            });
                        }),
                ),
        )
        // Scrollable flat list with hairline separators
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .id("appr-drawer-list")
                .when(total == 0, |this| {
                    this.child(
                        v_flex()
                            .px_4()
                            .py_8()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(palette.fs(13.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child("No pending approvals"),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(palette.text_muted)
                                    .child("Harness tool confirmations and Gateway capability asks will appear here."),
                            ),
                    )
                })
                // Harness Tool HITL items (distinct Standard vs High-Risk visual & safe-first semantics)
                .children(harness_items.into_iter().map(
                    |(tid, cid, tier, tool_name, target, cmd, reason)| {
                        let is_high = tier == ApprovalTier::HighRisk;
                        let confirming = confirm_id.as_deref() == Some(cid.as_str());
                        let cid_allow = cid.clone();
                        let cid_sess = cid.clone();
                        let cid_deny = cid.clone();
                        let cid_arm = cid.clone();
                        let st_allow = app_state.clone();
                        let st_sess = app_state.clone();
                        let st_deny = app_state.clone();
                        let st_arm = app_state.clone();
                        let st_cancel = app_state.clone();
                        let st_jump = app_state.clone();
                        let tid_jump = tid.clone();

                        v_flex()
                            .px_4()
                            .py_3p5()
                            .gap_2()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Icon::new(if is_high {
                                                    LucideIcon::ShieldAlert
                                                } else {
                                                    LucideIcon::SquareTerminal
                                                })
                                                .size(palette.icon(13.0))
                                                .text_color(if is_high {
                                                    palette.danger
                                                } else {
                                                    palette.accent
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(if is_high {
                                                        palette.danger
                                                    } else {
                                                        palette.text_secondary
                                                    })
                                                    .child(if is_high {
                                                        "High-Risk · Harness HITL"
                                                    } else {
                                                        "Harness · Tool HITL"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(if is_high {
                                                palette.danger
                                            } else {
                                                palette.warning
                                            })
                                            .child(if is_high {
                                                "M10 safety gate"
                                            } else {
                                                "Blocks active turn"
                                            }),
                                    ),
                            )
                            // Exact command & target scope
                            .child(
                                v_flex()
                                    .px_2p5()
                                    .py_2()
                                    .gap_0p5()
                                    .rounded_md()
                                    .bg(palette.bg_code)
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .child(format!("Tool: {tool_name}")),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(target),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(palette.text_secondary)
                                    .child(cmd),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(11.5))
                                    .text_color(palette.text_muted)
                                    .child(reason),
                            )
                            // Action buttons: safe-default-first for High-Risk; standard primary Allow for Standard
                            .child(if is_high {
                                v_flex()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                Button::new(ElementId::Name(
                                                    format!("drw-h-deny-{cid}").into(),
                                                ))
                                                .outline()
                                                .small()
                                                .label("Deny (Default)")
                                                .on_click(move |_, _, cx| {
                                                    let id = cid_deny.clone();
                                                    st_deny.update(cx, |s, cx| {
                                                        s.store.high_risk_confirm_id = None;
                                                        s.store.resolve_approval(
                                                            &id,
                                                            ApprovalDecision::Deny,
                                                        );
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .when(!confirming, |row| {
                                                row.child(
                                                    Button::new(ElementId::Name(
                                                        format!("drw-h-arm-{cid}").into(),
                                                    ))
                                                    .ghost()
                                                    .small()
                                                    .label("Allow Once…")
                                                    .on_click(move |_, _, cx| {
                                                        let id = cid_arm.clone();
                                                        st_arm.update(cx, |s, cx| {
                                                            s.store.high_risk_confirm_id = Some(id);
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                            })
                                            .child(div().flex_1())
                                            .child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("drw-h-jump-{cid}").into(),
                                                    ))
                                                    .flex_shrink_0()
                                                    .cursor_pointer()
                                                    .text_size(palette.fs(11.5))
                                                    .text_color(palette.text_muted)
                                                    .hover(|s| s.text_color(palette.accent))
                                                    .on_click(move |_, _, cx| {
                                                        let tid = tid_jump.clone();
                                                        st_jump.update(cx, |s, cx| {
                                                            s.store.primary_mode =
                                                                PrimaryMode::Workspace;
                                                            s.store.select_thread(&tid);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child("Thread"),
                                            ),
                                    )
                                    .when(confirming, |col| {
                                        col.child(
                                            h_flex()
                                                .pt_1()
                                                .gap_2()
                                                .items_center()
                                                .border_t_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(palette.danger)
                                                        .child("Confirm destructive action once?"),
                                                )
                                                .child(
                                                    Button::new(ElementId::Name(
                                                        format!("drw-h-confirm-{cid}").into(),
                                                    ))
                                                    .danger()
                                                    .small()
                                                    .label("Confirm Allow")
                                                    .on_click(move |_, _, cx| {
                                                        let id = cid_allow.clone();
                                                        st_allow.update(cx, |s, cx| {
                                                            s.store.high_risk_confirm_id = None;
                                                            s.store.resolve_approval(
                                                                &id,
                                                                ApprovalDecision::AllowOnce,
                                                            );
                                                            cx.notify();
                                                        });
                                                    }),
                                                )
                                                .child(
                                                    Button::new(ElementId::Name(
                                                        format!("drw-h-cancel-{cid}").into(),
                                                    ))
                                                    .ghost()
                                                    .small()
                                                    .label("Cancel")
                                                    .on_click(move |_, _, cx| {
                                                        st_cancel.update(cx, |s, cx| {
                                                            s.store.high_risk_confirm_id = None;
                                                            cx.notify();
                                                        });
                                                    }),
                                                ),
                                        )
                                    })
                                    .into_any_element()
                            } else {
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new(ElementId::Name(
                                            format!("drw-h-allow-{cid}").into(),
                                        ))
                                        .primary()
                                        .small()
                                        .label("Allow Once")
                                        .on_click(move |_, _, cx| {
                                            let id = cid_allow.clone();
                                            st_allow.update(cx, |s, cx| {
                                                s.store.resolve_approval(
                                                    &id,
                                                    ApprovalDecision::AllowOnce,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(
                                        Button::new(ElementId::Name(
                                            format!("drw-h-sess-{cid}").into(),
                                        ))
                                        .outline()
                                        .small()
                                        .label("Session")
                                        .on_click(move |_, _, cx| {
                                            let id = cid_sess.clone();
                                            st_sess.update(cx, |s, cx| {
                                                s.store.resolve_approval(
                                                    &id,
                                                    ApprovalDecision::AllowSession,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(
                                        Button::new(ElementId::Name(
                                            format!("drw-h-deny-{cid}").into(),
                                        ))
                                        .danger()
                                        .small()
                                        .label("Deny")
                                        .on_click(move |_, _, cx| {
                                            let id = cid_deny.clone();
                                            st_deny.update(cx, |s, cx| {
                                                s.store
                                                    .resolve_approval(&id, ApprovalDecision::Deny);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .id(ElementId::Name(
                                                format!("drw-h-jump-{cid}").into(),
                                            ))
                                            .cursor_pointer()
                                            .text_size(palette.fs(11.5))
                                            .text_color(palette.text_muted)
                                            .hover(|s| s.text_color(palette.accent))
                                            .on_click(move |_, _, cx| {
                                                let tid = tid_jump.clone();
                                                st_jump.update(cx, |s, cx| {
                                                    s.store.primary_mode = PrimaryMode::Workspace;
                                                    s.store.select_thread(&tid);
                                                    cx.notify();
                                                });
                                            })
                                            .child("Open thread"),
                                    )
                                    .into_any_element()
                            })
                    },
                ))
                // Gateway Capability Ask items
                .children(gateway_items.into_iter().map(|appr| {
                    let aid_once = appr.approval_id.clone();
                    let aid_sess = appr.approval_id.clone();
                    let aid_deny = appr.approval_id.clone();
                    let st_once = app_state.clone();
                    let st_sess = app_state.clone();
                    let st_deny = app_state.clone();

                    v_flex()
                        .px_4()
                        .py_3p5()
                        .gap_2()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(LucideIcon::Shield)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.brand_mocha),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(11.5))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_secondary)
                                                .child(format!(
                                                    "Gateway · {}",
                                                    appr.capability_kind
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child("Fail-closed TTL"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(13.0))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(appr.capability_name.clone()),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "{} · {}",
                                    appr.source, appr.side_effects_hint
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new(ElementId::Name(
                                        format!("drw-gw-once-{}", appr.approval_id).into(),
                                    ))
                                    .primary()
                                    .small()
                                    .label("Allow Once")
                                    .on_click(move |_, _, cx| {
                                        let id = aid_once.clone();
                                        st_once.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_once", cx);
                                        });
                                    }),
                                )
                                .child(
                                    Button::new(ElementId::Name(
                                        format!("drw-gw-sess-{}", appr.approval_id).into(),
                                    ))
                                    .outline()
                                    .small()
                                    .label("Allow Session")
                                    .on_click(move |_, _, cx| {
                                        let id = aid_sess.clone();
                                        st_sess.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_session", cx);
                                        });
                                    }),
                                )
                                .child(
                                    Button::new(ElementId::Name(
                                        format!("drw-gw-deny-{}", appr.approval_id).into(),
                                    ))
                                    .danger()
                                    .small()
                                    .label("Deny")
                                    .on_click(move |_, _, cx| {
                                        let id = aid_deny.clone();
                                        st_deny.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "deny_once", cx);
                                        });
                                    }),
                                ),
                        )
                })),
        )
        // Footer link to full history in Settings
        .child(
            h_flex()
                .px_4()
                .py_2p5()
                .justify_between()
                .items_center()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    div()
                        .text_size(palette.fs(11.5))
                        .text_color(palette.text_muted)
                        .child("Full approval audit log"),
                )
                .child(
                    div()
                        .id("appr-drawer-history")
                        .cursor_pointer()
                        .text_size(palette.fs(11.5))
                        .text_color(palette.accent)
                        .on_click(move |_, _, cx| {
                            st_history.update(cx, |s, cx| {
                                s.store.primary_mode = PrimaryMode::Settings;
                                s.store.settings_tab = SettingsTab::Gateway;
                                s.store.approvals_drawer_open = false;
                                cx.notify();
                            });
                        })
                        .child("View history →"),
                ),
        )
}
