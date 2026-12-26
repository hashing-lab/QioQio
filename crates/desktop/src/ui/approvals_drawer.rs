use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{ApprovalDecision, ApprovalTier};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

/// Flat, non-blocking right Approvals Drawer uniting Harness Tool HITL and Gateway Capability
/// approvals while strictly preserving their distinct scope, TTL, and execution semantics.
///
/// Anti-AI UI: flat layout with hairline separators, plain icons + text (no capsules/nested cards),
/// standard rectangular desktop buttons, and restrained Danger styling.
pub fn render_approvals_drawer(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    _window: &Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let harness_items = store.pending_harness_approvals();
    let session_approvals: std::collections::HashSet<_> = harness_items.iter()
        .filter(|(_, id, ..)| store.supports_session_approval(id))
        .map(|(_, id, ..)| id.clone()).collect();
    let session_all_approvals: std::collections::HashSet<_> = harness_items.iter()
        .filter(|(_, id, ..)| store.supports_session_all_approval(id))
        .map(|(_, id, ..)| id.clone()).collect();
    let gateway_items = store.live_gateway_approvals.clone();
    let confirm_id = store.high_risk_confirm_id.clone();
    let total = harness_items.len() + gateway_items.len();

    let st_close = app_state.clone();
    let st_history = app_state.clone();

    v_flex()
        .id("approvals-drawer")
        .w(px(360.0))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(palette.bg_sidebar)
        .border_l_1()
        .border_color(palette.border_subtle)
        .test_support()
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
                                .child(tr(locale, "Approvals", "审批中心")),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::ZhCn => format!("{total} 项待审批"),
                                    Locale::EnUs => format!("{total} pending"),
                                }),
                        ),
                )
                .child(
                    icon_button(
                        "appr-drawer-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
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
                                    .child(tr(locale, "No pending approvals", "暂无待处理审批")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Harness tool confirmations and Gateway capability asks will appear here.",
                                        "Harness 工具确认与网关权限审批请求都会集中显示在这里。",
                                    )),
                            ),
                    )
                })
                // Harness Tool HITL items (distinct Standard vs High-Risk visual & safe-first semantics)
                .children(harness_items.into_iter().map(
                    |(tid, cid, tier, tool_name, target, cmd, reason)| {
                        let is_high = tier == ApprovalTier::HighRisk;
                        let allow_session = session_approvals.contains(&cid);
                        let allow_session_all = session_all_approvals.contains(&cid);
                        let confirming = confirm_id.as_deref() == Some(cid.as_str());
                        let cid_allow = cid.clone();
                        let cid_sess = cid.clone();
                        let cid_sess_all = cid.clone();
                        let cid_deny = cid.clone();
                        let cid_arm = cid.clone();
                        let st_allow = app_state.clone();
                        let st_sess = app_state.clone();
                        let st_sess_all = app_state.clone();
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
                                                        tr(
                                                            locale,
                                                            "High-Risk · Harness HITL",
                                                            "高危 · Harness HITL",
                                                        )
                                                    } else {
                                                        tr(
                                                            locale,
                                                            "Harness · Tool HITL",
                                                            "Harness · 工具人工确认",
                                                        )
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
                                                tr(locale, "M10 safety gate", "M10 安全拦截")
                                            } else {
                                                tr(
                                                    locale,
                                                    "Blocks active turn",
                                                    "阻塞当前轮次",
                                                )
                                            }),
                                    ),
                            )
                            // Exact command & target scope (omit empty lines/boxes)
                            .child({
                                let has_target = !target.trim().is_empty();
                                let target_val = target.clone();
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px_2p5()
                                    .py_2()
                                    .gap_0p5()
                                    .rounded_md()
                                    .bg(palette.bg_code)
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .child(match locale {
                                                Locale::ZhCn => format!("工具: {tool_name}"),
                                                Locale::EnUs => format!("Tool: {tool_name}"),
                                            }),
                                    )
                                    .when(has_target, |box_el| {
                                        box_el.child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("drw-h-target-{cid}").into(),
                                                ))
                                                .w_full()
                                                .min_w_0()
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fs(12.0))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(target_val)
                                                .test_support(),
                                        )
                                    })
                            })
                            .when(
                                !cmd.trim().is_empty() && cmd.trim() != target.trim(),
                                |card| {
                                    card.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_secondary)
                                            .child(cmd),
                                    )
                                },
                            )
                            .when(
                                !reason.trim().is_empty() && reason.trim() != target.trim(),
                                |card| {
                                    let localized = crate::ui::messages_timeline::cards::localize_approval_reason(
                                        &reason, locale,
                                    );
                                    card.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(palette.fs(11.5))
                                            .line_height(gpui_kit::relative(1.45))
                                            .text_color(palette.text_muted)
                                            .child(localized),
                                    )
                                },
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
                                                action_button(
                                                    ElementId::Name(
                                                        format!("drw-h-deny-{cid}").into(),
                                                    ),
                                                    tr(locale, "Deny (Default)", "拒绝（默认）"),
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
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
                                                    action_button(
                                                        ElementId::Name(
                                                            format!("drw-h-arm-{cid}").into(),
                                                        ),
                                                        tr(locale, "Allow Once…", "仅允许本次…"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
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
                                                    .child(tr(locale, "Thread", "跳转对话")),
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
                                                        .child(tr(
                                                            locale,
                                                            "Confirm destructive action once?",
                                                            "确认仅本次放行该高危操作？",
                                                        )),
                                                )
                                                .child(
                                                    action_button(
                                                        ElementId::Name(
                                                            format!("drw-h-confirm-{cid}").into(),
                                                        ),
                                                        tr(locale, "Confirm Allow", "确认允许"),
                                                        ControlTone::Danger,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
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
                                                    action_button(
                                                        ElementId::Name(
                                                            format!("drw-h-cancel-{cid}").into(),
                                                        ),
                                                        tr(locale, "Cancel", "取消"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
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
                                    .flex_wrap()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        action_button(
                                            ElementId::Name(
                                                format!("drw-h-allow-{cid}").into(),
                                            ),
                                            tr(locale, "Allow Once", "仅允许本次"),
                                            ControlTone::Primary,
                                            ControlSize::Compact,
                                            palette,
                                        )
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
                                    .when(allow_session, |row| row.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("drw-h-sess-{cid}").into(),
                                            ),
                                            if allow_session_all {
                                                tr(locale, "Allow Dir", "允许此目录")
                                            } else {
                                                tr(locale, "Session", "本会话允许")
                                            },
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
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
                                    ))
                                    .when(allow_session_all, |row| row.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("drw-h-sess-all-{cid}").into(),
                                            ),
                                            tr(locale, "Always Read", "本会话永远允许读取"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let id = cid_sess_all.clone();
                                            st_sess_all.update(cx, |s, cx| {
                                                s.store.resolve_approval(
                                                    &id,
                                                    ApprovalDecision::AllowSessionAll,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    ))
                                    .child(
                                        action_button(
                                            ElementId::Name(
                                                format!("drw-h-deny-{cid}").into(),
                                            ),
                                            tr(locale, "Deny", "拒绝"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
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
                                            .child(tr(locale, "Open thread", "打开对话")),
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
                                            crate::ui::controls::inline_label(
                                                match locale {
                                                    Locale::ZhCn => {
                                                        format!("网关 · {}", appr.capability_kind)
                                                    }
                                                    Locale::EnUs => {
                                                        format!("Gateway · {}", appr.capability_kind)
                                                    }
                                                },
                                                palette.fs(11.5),
                                                palette,
                                            )
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(tr(locale, "Fail-closed TTL", "默认关闭 TTL")),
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
                                    action_button(
                                        ElementId::Name(
                                            format!("drw-gw-once-{}", appr.approval_id).into(),
                                        ),
                                        tr(locale, "Allow Once", "仅允许本次"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = aid_once.clone();
                                        st_once.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_once", cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("drw-gw-sess-{}", appr.approval_id).into(),
                                        ),
                                        tr(locale, "Allow Session", "本会话允许"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let id = aid_sess.clone();
                                        st_sess.update(cx, |s, cx| {
                                            s.decide_gateway_approval(id, "allow_session", cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("drw-gw-deny-{}", appr.approval_id).into(),
                                        ),
                                        tr(locale, "Deny", "拒绝"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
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
                        .child(tr(locale, "Full approval audit log", "完整审批审计日志")),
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
                        .child(tr(locale, "View history →", "查看历史 →")),
                ),
        )
}
