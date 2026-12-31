//! Evidence Ledger sub-view for the Blackboard panel:
//! - Verified / Pending / Rejected Deliverables with clickable `from_facts` & `evidence_event_id` jump
//! - Attempt Ledger (`HardClosed`, `ScopedTried`, `EnvError`, `ReopenCandidate`) with command
//!   snapshots, exit codes, and direct jump into Event Tree (`events.jsonl`).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_plugins::m04_state_blackboard::{
    AttemptRecord, AttemptStatus, DeliverableRecord, DeliverableStatus, EvidenceGrade,
};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, BlackboardSnapshot};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

use super::{render_soft_pill, render_subtab_empty_card};

pub(super) fn render_ledger_view(
    app_state: &Entity<AppState>,
    snapshot: &BlackboardSnapshot,
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    if !snapshot.has_ledger_data() {
        return render_subtab_empty_card(
            LucideIcon::CircleCheck,
            tr(locale, "No evidence ledger records yet", "暂无证据账本记录"),
            tr(
                locale,
                "Recorded attempts and verified deliverables appear here with clickable links to their underlying event logs.",
                "当智能体记录尝试结果（硬关闭 / 限定尝试 / 环境异常）或提交可核验交付物时，将在此展示并支持跳转对应原始事件证据。",
            ),
            palette,
        );
    }

    let delivs_section = render_deliverables_section(app_state, &snapshot.deliverables, locale, palette);
    let attempts_section = render_attempts_section(app_state, &snapshot.attempts, locale, palette);

    if expanded_wide && !snapshot.deliverables.is_empty() && !snapshot.attempts.is_empty() {
        h_flex()
            .w_full()
            .items_start()
            .gap_4()
            .child(div().flex_1().min_w_0().child(delivs_section))
            .child(div().flex_1().min_w_0().child(attempts_section))
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .gap_4()
            .when(!snapshot.deliverables.is_empty(), |col| {
                col.child(delivs_section)
            })
            .when(!snapshot.attempts.is_empty(), |col| {
                col.child(attempts_section)
            })
            .into_any_element()
    }
}

fn render_deliverables_section(
    app_state: &Entity<AppState>,
    deliverables: &[DeliverableRecord],
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let verified = deliverables
        .iter()
        .filter(|d| d.status == DeliverableStatus::Verified)
        .count();

    v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::CircleCheck)
                                .size(palette.icon(13.5))
                                .text_color(palette.success),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => {
                                        format!("Deliverables ({verified}/{})", deliverables.len())
                                    }
                                    Locale::ZhCn => {
                                        format!("交付物 ({verified}/{})", deliverables.len())
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "Record before report", "先记后报")),
                ),
        )
        .children(deliverables.iter().map(|d| {
            let (st_label, st_fg, st_bg) = match d.status {
                DeliverableStatus::Verified => (
                    tr(locale, "Verified", "已核验"),
                    palette.success,
                    palette.success_soft,
                ),
                DeliverableStatus::Pending => (
                    tr(locale, "Pending", "待核验"),
                    palette.warning,
                    palette.warning_soft,
                ),
                DeliverableStatus::Rejected => (
                    tr(locale, "Rejected", "已驳回"),
                    palette.danger,
                    palette.danger_soft,
                ),
            };
            let st_ev = app_state.clone();
            let ev_id = d.evidence_event_id.clone();

            v_flex()
                .id(ElementId::Name(format!("bb-deliv-{}", d.id).into()))
                .test_support()
                .w_full()
                .p_3()
                .gap_2()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(if d.status == DeliverableStatus::Verified {
                    palette.success.opacity(0.32)
                } else {
                    palette.border_subtle
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(render_soft_pill(
                                    st_label,
                                    st_bg,
                                    st_fg,
                                    st_fg.opacity(0.28),
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(d.name.clone()),
                                ),
                        )
                        .child(render_soft_pill(
                            d.kind.clone(),
                            palette.bg_surface_elevated,
                            palette.text_muted,
                            palette.border_subtle,
                            palette,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .rounded_sm()
                        .bg(palette.bg_code)
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(d.value.clone()),
                )
                .when(!d.from_facts.is_empty(), |card| {
                    card.child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(locale, "From:", "依据:")),
                            )
                            .children(d.from_facts.iter().map(|fk| {
                                let st_fk = app_state.clone();
                                let target_k = fk.clone();
                                div()
                                    .id(ElementId::Name(
                                        format!("bb-deliv-fact-{}-{fk}", d.id).into(),
                                    ))
                                    .cursor_pointer()
                                    .px_1p5()
                                    .py(px(1.5))
                                    .rounded_sm()
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent.opacity(0.25))
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.accent)
                                    .on_click(move |_, _, cx| {
                                        st_fk.update(cx, |s, cx| {
                                            s.store.open_blackboard_at_key(Some(&target_k));
                                            cx.notify();
                                        });
                                    })
                                    .child(fk.clone())
                            })),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(match (&d.verifier, &d.verification_detail) {
                                    (Some(v), Some(det)) => {
                                        format!("{} · {v} ({det})", d.author.as_str())
                                    }
                                    (Some(v), None) => format!("{} · {v}", d.author.as_str()),
                                    _ => d.author.as_str().to_owned(),
                                }),
                        )
                        .when_some(ev_id, |row, eid| {
                            let short_ev: String = eid.chars().take(12).collect();
                            row.child(
                                action_button(
                                    ElementId::Name(format!("bb-deliv-ev-{}", d.id).into()),
                                    format!(
                                        "{} {short_ev}",
                                        tr(locale, "Evidence", "证据")
                                    ),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::GitBranch))
                                .on_click(move |_, _, cx| {
                                    st_ev.update(cx, |s, cx| {
                                        s.store.jump_to_event_from_blackboard(&eid);
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
        }))
        .into_any_element()
}

fn render_attempts_section(
    app_state: &Entity<AppState>,
    attempts: &[AttemptRecord],
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let hard_closed = attempts
        .iter()
        .filter(|a| a.grade == EvidenceGrade::HardClosed)
        .count();
    let scoped = attempts
        .iter()
        .filter(|a| a.grade == EvidenceGrade::ScopedTried)
        .count();
    let env_err = attempts
        .iter()
        .filter(|a| a.grade == EvidenceGrade::EnvError)
        .count();
    let reopened = attempts
        .iter()
        .filter(|a| a.status == AttemptStatus::ReopenCandidate)
        .count();

    v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_1p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Shield)
                                .size(palette.icon(13.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => format!("Attempts ({})", attempts.len()),
                                    Locale::ZhCn => format!("尝试账本 ({})", attempts.len()),
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .when(hard_closed > 0, |r| {
                            r.child(render_soft_pill(
                                format!("{} {hard_closed}", tr(locale, "Hard closed", "硬关闭")),
                                palette.bg_surface_elevated,
                                palette.text_secondary,
                                palette.border_subtle,
                                palette,
                            ))
                        })
                        .when(scoped > 0, |r| {
                            r.child(render_soft_pill(
                                format!("{} {scoped}", tr(locale, "Scoped", "限定尝试")),
                                palette.warning_soft,
                                palette.warning,
                                palette.warning.opacity(0.24),
                                palette,
                            ))
                        })
                        .when(reopened > 0, |r| {
                            r.child(render_soft_pill(
                                format!("{} {reopened}", tr(locale, "Reopen", "待重开")),
                                palette.purple_soft,
                                palette.purple,
                                palette.purple.opacity(0.24),
                                palette,
                            ))
                        })
                        .when(env_err > 0, |r| {
                            r.child(render_soft_pill(
                                format!("{} {env_err}", tr(locale, "Env error", "环境异常")),
                                palette.danger_soft,
                                palette.danger,
                                palette.danger.opacity(0.24),
                                palette,
                            ))
                        }),
                ),
        )
        .children(attempts.iter().map(|att| {
            let (grade_lbl, grade_fg, grade_bg) = match att.grade {
                EvidenceGrade::HardClosed => (
                    tr(locale, "Hard closed", "硬关闭"),
                    palette.text_secondary,
                    palette.bg_surface_elevated,
                ),
                EvidenceGrade::ScopedTried => (
                    tr(locale, "Scoped tried", "限定尝试"),
                    palette.warning,
                    palette.warning_soft,
                ),
                EvidenceGrade::EnvError => (
                    tr(locale, "Env error", "环境异常"),
                    palette.danger,
                    palette.danger_soft,
                ),
            };
            let is_reopen = att.status == AttemptStatus::ReopenCandidate;
            let st_ev = app_state.clone();
            let ev_id = att.evidence_event_id.clone();
            let short_ev: String = ev_id.chars().take(12).collect();

            v_flex()
                .id(ElementId::Name(format!("bb-attempt-{}", att.id).into()))
                .test_support()
                .w_full()
                .p_2p5()
                .gap_1p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(if is_reopen {
                    palette.purple.opacity(0.45)
                } else {
                    palette.border_subtle
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(render_soft_pill(
                                    grade_lbl,
                                    grade_bg,
                                    grade_fg,
                                    grade_fg.opacity(0.24),
                                    palette,
                                ))
                                .when(is_reopen, |r| {
                                    r.child(render_soft_pill(
                                        tr(locale, "Reopen", "待重开"),
                                        palette.purple_soft,
                                        palette.purple,
                                        palette.purple.opacity(0.32),
                                        palette,
                                    ))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(att.target.clone()),
                                ),
                        )
                        .child(render_soft_pill(
                            att.vector.clone(),
                            palette.accent_soft,
                            palette.accent,
                            palette.accent.opacity(0.24),
                            palette,
                        )),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_secondary)
                        .truncate()
                        .child(format!(
                            "{} ({} items){}",
                            att.input_scope.summary,
                            att.input_scope.count,
                            att.note
                                .as_deref()
                                .map(|n| format!(" — {n}"))
                                .unwrap_or_default()
                        )),
                )
                .when_some(att.command_snapshot.as_deref(), |card, cmd| {
                    let exit_tag = att
                        .exit_code
                        .map(|c| format!(" [exit {c}]"))
                        .unwrap_or_default();
                    card.child(
                        div()
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(palette.bg_code)
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(format!("$ {cmd}{exit_tag}")),
                    )
                })
                .when_some(att.reopened_by_fact.as_ref(), |card, fact_key| {
                    let st_fk = app_state.clone();
                    let fk = fact_key.clone();
                    card.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(palette.purple_soft)
                            .child(
                                Icon::new(LucideIcon::Sparkles)
                                    .size(palette.icon(11.5))
                                    .text_color(palette.purple),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(
                                        format!("bb-att-reopen-{}-{}", att.id, fact_key).into(),
                                    ))
                                    .cursor_pointer()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.purple)
                                    .truncate()
                                    .on_click(move |_, _, cx| {
                                        st_fk.update(cx, |s, cx| {
                                            s.store.open_blackboard_at_key(Some(&fk));
                                            cx.notify();
                                        });
                                    })
                                    .child(match locale {
                                        Locale::EnUs => format!("Reopened by fact: {fact_key}"),
                                        Locale::ZhCn => format!("由新事实重开：{fact_key}"),
                                    }),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(att.author.as_str().to_owned()),
                        )
                        .when(!ev_id.is_empty(), |row| {
                            row.child(
                                action_button(
                                    ElementId::Name(format!("bb-att-ev-{}", att.id).into()),
                                    format!("{} {short_ev}", tr(locale, "Event", "查看证据")),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::GitBranch))
                                .on_click(move |_, _, cx| {
                                    st_ev.update(cx, |s, cx| {
                                        s.store.jump_to_event_from_blackboard(&ev_id);
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
        }))
        .into_any_element()
}
