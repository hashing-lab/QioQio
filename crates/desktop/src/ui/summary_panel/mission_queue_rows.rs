//! Unit rows, Cloud Web Worker sub-block, and budget meter for the Mission Queue panel.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, div, px,
};
use qioqio_daemon::protocol::{MissionStatus, UnitStatus};

use crate::domain::{CloudWorkerTaskUiRow, MissionSnapshotSummary, MissionUnitUiRow};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, inline_label, status_label,
};

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn unit_status_color(status: UnitStatus, palette: &DesktopPalette) -> gpui_kit::Hsla {
    match status {
        UnitStatus::Running => palette.status_running,
        UnitStatus::Queued => palette.accent,
        UnitStatus::Paused | UnitStatus::Suspended => palette.warning,
        UnitStatus::BudgetExhausted | UnitStatus::Failed => palette.danger,
        UnitStatus::Succeeded => palette.success,
        UnitStatus::Cancelled => palette.text_muted,
    }
}

fn unit_status_label(status: UnitStatus, locale: Locale) -> &'static str {
    match status {
        UnitStatus::Running => tr(locale, "Running", "运行中"),
        UnitStatus::Queued => tr(locale, "Queued", "排队"),
        UnitStatus::Paused => tr(locale, "Paused", "已暂停"),
        UnitStatus::Suspended => tr(locale, "Suspended", "已挂起"),
        UnitStatus::BudgetExhausted => tr(locale, "Budget", "预算耗尽"),
        UnitStatus::Failed => tr(locale, "Failed", "失败"),
        UnitStatus::Succeeded => tr(locale, "Done", "已完成"),
        UnitStatus::Cancelled => tr(locale, "Cancelled", "已取消"),
    }
}

pub(super) fn render_budget_meter(
    app_state: &Entity<AppState>,
    mission: &MissionSnapshotSummary,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let tok_ratio = if mission.mission_token_budget > 0 {
        Some((mission.total_tokens_used as f32 / mission.mission_token_budget as f32).clamp(0.0, 1.0))
    } else {
        None
    };
    let wall_ratio = if mission.mission_wall_budget_secs > 0 {
        Some((mission.wall_secs_used as f32 / mission.mission_wall_budget_secs as f32).clamp(0.0, 1.0))
    } else {
        None
    };
    let max_ratio = tok_ratio.into_iter().chain(wall_ratio).fold(0.0_f32, f32::max);
    let bar_color = if mission.is_budget_exhausted() || max_ratio >= 0.98 {
        palette.danger
    } else if max_ratio >= 0.80 {
        palette.warning
    } else {
        palette.accent
    };

    let tok_label = if mission.mission_token_budget > 0 {
        format!(
            "{}/{} tok",
            format_compact_tokens(mission.total_tokens_used),
            format_compact_tokens(mission.mission_token_budget)
        )
    } else {
        format!("{} tok", format_compact_tokens(mission.total_tokens_used))
    };
    let wall_label = if mission.mission_wall_budget_secs > 0 {
        format!("{}s/{}s", mission.wall_secs_used, mission.mission_wall_budget_secs)
    } else {
        format!("{}s", mission.wall_secs_used)
    };

    let can_extend = mission.mission_id.is_some()
        && (mission.is_budget_exhausted() || mission.status == Some(MissionStatus::Paused));
    let extend_mission_id = mission.mission_id.clone();
    let st_extend = app_state.clone();

    v_flex()
        .id("mission-budget-meter")
        .w_full()
        .min_w_0()
        .px_2()
        .gap_1()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(if mission.is_budget_exhausted() {
                            palette.danger
                        } else {
                            palette.text_muted
                        })
                        .child(format!("{tok_label} · {wall_label}")),
                )
                .when(can_extend, |row| {
                    let mid = extend_mission_id.clone().unwrap_or_default();
                    row.child(
                        action_button(
                            "mission-extend-budget",
                            tr(locale, "+Budget", "+预算"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_extend.update(cx, |s, cx| {
                                s.extend_mission_budget(
                                    mid.clone(),
                                    None,
                                    Some(50_000),
                                    Some(600),
                                    cx,
                                );
                            });
                        }),
                    )
                }),
        )
        .when(tok_ratio.is_some() || wall_ratio.is_some(), |col| {
            let fill = if max_ratio <= 0.0 { 0.0 } else { max_ratio.max(0.04) };
            col.child(
                div()
                    .w_full()
                    .h(px(3.0))
                    .rounded_full()
                    .bg(palette.border_subtle)
                    .overflow_hidden()
                    .child(div().h_full().rounded_full().bg(bar_color).w(gpui_kit::relative(fill))),
            )
        })
        .test_support()
        .into_any_element()
}

fn render_meta_tag(
    id: ElementId,
    icon: Option<LucideIcon>,
    text: String,
    fg: gpui_kit::Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .id(id)
        .items_center()
        .gap_0p5()
        .flex_shrink_0()
        .when_some(icon, |el, ic| {
            el.child(Icon::new(ic).size(palette.icon(10.0)).text_color(fg))
        })
        .child(
            inline_label(text, palette.fonts.micro, palette)
                .font_family(palette.mono_font_family)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(fg),
        )
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_unit_row(
    app_state: &Entity<AppState>,
    mission_id: Option<&str>,
    unit: &MissionUnitUiRow,
    steering_here: bool,
    steer_input: Option<&Entity<InputState>>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let uid = unit.unit_id.clone();
    let mid_opt = mission_id.map(str::to_owned);
    let can_pause = unit.status == UnitStatus::Running;
    let can_cold_pause = matches!(unit.status, UnitStatus::Running | UnitStatus::Paused)
        && unit
            .resource_lock
            .as_deref()
            .is_some_and(|l| !l.trim().is_empty());
    let can_resume = matches!(
        unit.status,
        UnitStatus::Paused | UnitStatus::Suspended | UnitStatus::BudgetExhausted
    );
    let is_terminal = matches!(
        unit.status,
        UnitStatus::Succeeded | UnitStatus::Failed | UnitStatus::Cancelled
    );
    let is_budget_exhausted = unit.status == UnitStatus::BudgetExhausted;
    let status_fg = unit_status_color(unit.status, palette);
    let status_text = unit_status_label(unit.status, locale);

    let findings_text = match locale {
        Locale::EnUs => format!(
            "{} verified / {} cand",
            unit.verified_findings, unit.candidate_findings
        ),
        Locale::ZhCn => format!(
            "{} 已验证 / {} 候选",
            unit.verified_findings, unit.candidate_findings
        ),
    };

    let mut actions = h_flex().flex_shrink_0().items_center().gap_0p5();
    if let Some(ref mid) = mid_opt {
        if can_pause {
            let st = app_state.clone();
            let mid_c = mid.clone();
            let uid_c = uid.clone();
            let tip = tr(locale, "Pause unit", "暂停单元");
            actions = actions.child(
                icon_button(
                    ElementId::Name(format!("mission-unit-pause-{uid}").into()),
                    LucideIcon::Pause,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(tip)
                .tooltip(tip)
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.pause_mission_unit(mid_c.clone(), uid_c.clone(), false, cx);
                    });
                }),
            );
        } else if can_resume {
            let st = app_state.clone();
            let mid_c = mid.clone();
            let uid_c = uid.clone();
            let tip = tr(locale, "Resume unit", "恢复单元");
            actions = actions.child(
                icon_button(
                    ElementId::Name(format!("mission-unit-resume-{uid}").into()),
                    LucideIcon::Play,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(tip)
                .tooltip(tip)
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.resume_mission_unit(mid_c.clone(), uid_c.clone(), cx);
                    });
                }),
            );
        }

        if can_cold_pause {
            let st = app_state.clone();
            let mid_c = mid.clone();
            let uid_c = uid.clone();
            let tip = tr(locale, "Suspend & release lock", "挂起并释放锁");
            actions = actions.child(
                icon_button(
                    ElementId::Name(format!("mission-unit-cold-pause-{uid}").into()),
                    LucideIcon::LockOpen,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(tip)
                .tooltip(tip)
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.pause_mission_unit(mid_c.clone(), uid_c.clone(), true, cx);
                    });
                }),
            );
        }

        if is_budget_exhausted {
            let st = app_state.clone();
            let mid_c = mid.clone();
            let uid_c = uid.clone();
            let tip = tr(locale, "Extend unit budget", "追加单元预算");
            actions = actions.child(
                action_button(
                    ElementId::Name(format!("mission-unit-budget-{uid}").into()),
                    tr(locale, "+Budget", "+预算"),
                    ControlTone::Secondary,
                    ControlSize::Compact,
                    palette,
                )
                .tooltip(tip)
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.extend_mission_budget(
                            mid_c.clone(),
                            Some(uid_c.clone()),
                            Some(50_000),
                            Some(600),
                            cx,
                        );
                    });
                }),
            );
        }

        if !is_terminal {
            let st_steer = app_state.clone();
            let uid_steer = uid.clone();
            let steer_tip = tr(locale, "Steer unit", "纠偏引导");
            actions = actions.child(
                icon_button(
                    ElementId::Name(format!("mission-unit-steer-{uid}").into()),
                    LucideIcon::MessageSquare,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(steer_tip)
                .tooltip(steer_tip)
                .on_click(move |_, window, cx| {
                    let focus_target = st_steer.update(cx, |s, cx| {
                        if s.store.summary_expand.mission_steer_unit_id.as_deref()
                            == Some(uid_steer.as_str())
                        {
                            s.store.summary_expand.mission_steer_unit_id = None;
                            None
                        } else {
                            s.store.summary_expand.mission_steer_unit_id = Some(uid_steer.clone());
                            let inp = super::mission_queue::ensure_mission_steer_input(
                                &mut s.store,
                                &st_steer,
                                locale,
                                window,
                                cx,
                            );
                            Some(inp)
                        }
                    });
                    if let Some(inp) = focus_target {
                        inp.update(cx, |i, cx| i.set_value("", window, cx));
                        inp.read(cx).focus_handle(cx).focus(window, cx);
                    }
                    st_steer.update(cx, |_, cx| cx.notify());
                }),
            );

            let st_cancel = app_state.clone();
            let mid_cancel = mid.clone();
            let uid_cancel = uid.clone();
            let cancel_tip = tr(locale, "Cancel unit", "取消单元");
            actions = actions.child(
                icon_button(
                    ElementId::Name(format!("mission-unit-cancel-{uid}").into()),
                    LucideIcon::X,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(cancel_tip)
                .tooltip(cancel_tip)
                .on_click(move |_, _, cx| {
                    st_cancel.update(cx, |s, cx| {
                        s.cancel_mission_unit(mid_cancel.clone(), Some(uid_cancel.clone()), cx);
                    });
                }),
            );
        }
    }

    let st_inspect = app_state.clone();
    let uid_inspect = uid.clone();
    let inspect_tip = tr(locale, "Inspect unit session", "查看单元对话");
    actions = actions.child(
        icon_button(
            ElementId::Name(format!("mission-unit-inspect-{uid}").into()),
            LucideIcon::Eye,
            ControlSize::Compact,
            palette,
        )
        .accessibility_label(inspect_tip)
        .tooltip(inspect_tip)
        .on_click(move |_, _, cx| {
            st_inspect.update(cx, |s, cx| {
                s.inspect_mission_unit(uid_inspect.clone(), cx);
            });
        }),
    );

    let mut card = v_flex()
        .id(ElementId::Name(format!("mission-unit-row-{uid}").into()))
        .w_full()
        .min_w_0()
        .px_2()
        .py_1p5()
        .gap_1()
        .rounded(palette.controls.radius_md)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(6.5))
                                .rounded_full()
                                .bg(unit_status_color(unit.status, palette)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(unit.title.clone()),
                        )
                        .child(render_meta_tag(
                            ElementId::Name(format!("mission-unit-epoch-{uid}").into()),
                            None,
                            format!("E#{}", unit.epoch),
                            palette.text_muted,
                            palette,
                        )),
                )
                .child(actions),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(render_meta_tag(
                    ElementId::Name(format!("mission-unit-status-{uid}").into()),
                    None,
                    status_text.to_owned(),
                    status_fg,
                    palette,
                ))
                .when_some(
                    unit.resource_lock
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    |row, lock| {
                        row.child(render_meta_tag(
                            ElementId::Name(format!("mission-unit-lock-{uid}").into()),
                            Some(LucideIcon::Lock),
                            lock.to_owned(),
                            palette.text_secondary,
                            palette,
                        ))
                    },
                )
                .when_some(
                    unit.vantage
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    |row, vantage| {
                        row.child(render_meta_tag(
                            ElementId::Name(format!("mission-unit-vantage-{uid}").into()),
                            None,
                            vantage.to_owned(),
                            palette.purple,
                            palette,
                        ))
                    },
                )
                .child(
                    inline_label(findings_text, palette.fonts.micro, palette)
                        .text_color(palette.text_muted),
                ),
        );

    if steering_here
        && !is_terminal
        && let (Some(mid), Some(steer_input)) = (mid_opt, steer_input)
    {
        let st_send = app_state.clone();
        let inp_send = steer_input.clone();
        let uid_send = uid.clone();
        let mid_send = mid;
        card = card.child(
            h_flex()
                .id("mission-steer-bar")
                .w_full()
                .min_w_0()
                .pt_0p5()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .id("mission-steer-input")
                        .flex_1()
                        .min_w_0()
                        .child(with_input_edit_context_menu(
                            Input::new(steer_input).cleanable(false),
                            steer_input,
                            app_state,
                        ))
                        .test_support(),
                )
                .child(
                    action_button(
                        "mission-steer-send",
                        tr(locale, "Send", "发送"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, window, cx| {
                        let msg = inp_send.read(cx).value().to_string();
                        if !msg.trim().is_empty() {
                            st_send.update(cx, |s, cx| {
                                s.steer_mission_unit(mid_send.clone(), uid_send.clone(), msg, cx);
                            });
                            inp_send.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    }),
                )
                .test_support(),
        );
    }

    card.test_support().into_any_element()
}

pub(super) fn render_cloud_tasks_subblock(
    app_state: &Entity<AppState>,
    cloud_tasks: &[CloudWorkerTaskUiRow],
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let mut block = v_flex()
        .id("mission-cloud-tasks")
        .w_full()
        .min_w_0()
        .px_1()
        .pt_1()
        .gap_1()
        .child(
            h_flex()
                .w_full()
                .px_1()
                .items_center()
                .justify_between()
                .child(
                    inline_label(
                        tr(locale, "Cloud Worker", "云端 Worker"),
                        palette.fonts.micro,
                        palette,
                    )
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_secondary),
                )
                .child(
                    inline_label(cloud_tasks.len().to_string(), palette.fonts.micro, palette)
                        .text_color(palette.text_muted),
                ),
        );

    for task in cloud_tasks {
        let tid = task.task_id.clone();
        let tid_click = tid.clone();
        let st_art = app_state.clone();
        let artifact_label = match locale {
            Locale::EnUs => format!("Artifacts ({})", task.artifact_count),
            Locale::ZhCn => format!("产物 ({})", task.artifact_count),
        };
        let status_color = match task.status.trim().to_ascii_lowercase().as_str() {
            "completed" => palette.success,
            "failed" => palette.danger,
            "leased" | "running" => palette.status_running,
            _ => palette.text_muted,
        };

        block = block.child(
            v_flex()
                .id(ElementId::Name(format!("mission-cloud-task-{tid}").into()))
                .w_full()
                .min_w_0()
                .px_1p5()
                .py_1()
                .gap_1()
                .rounded(palette.controls.radius_md)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(format!("{} · {}", task.task_id, task.status)),
                        )
                        .child(
                            inline_label(task.kind.clone(), palette.fonts.micro, palette)
                                .flex_shrink_0()
                                .text_color(status_color),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .when(task.is_untrusted(), |row| {
                            row.child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("mission-cloud-untrusted-{tid}").into(),
                                    ))
                                    .flex_shrink_0()
                                    .items_center()
                                    .child(status_label(
                                        tr(locale, "Untrusted", "未受信任"),
                                        palette.warning,
                                        palette.warning,
                                        palette,
                                    ))
                                    .test_support(),
                            )
                        })
                        .child(
                            action_button(
                                ElementId::Name(format!("mission-cloud-artifacts-{tid}").into()),
                                artifact_label,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Archive))
                            .on_click(move |_, _, cx| {
                                st_art.update(cx, |s, cx| {
                                    s.inspect_cloud_task_artifacts(tid_click.clone(), cx);
                                });
                            }),
                        ),
                )
                .test_support(),
        );
    }

    block.test_support().into_any_element()
}
