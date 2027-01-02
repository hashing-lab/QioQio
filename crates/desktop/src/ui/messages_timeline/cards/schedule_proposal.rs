//! Native GPUI inline review card for conversational scheduled-task creation (`ScheduleProposalCard`).
//!
//! Single-surface minimal layout (zero nested card boxes, zero verbose prose) with scannable
//! schedule metadata, expandable inline parameter tweaks, and explicit one-click confirmation.

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{ElementId, Entity, IntoElement, div, px};

use super::super::*;
use super::interaction_surface;
use crate::domain::{
    ScheduleProposalDraft, ScheduleProposalStatus, WorkMode, format_local_timestamp,
    format_schedule_trigger_label, preview_next_runs,
};
use crate::i18n::{Locale, tr};
use crate::state::app_state::schedule_conversation::trigger_kind_from_str;
use crate::state::{AppState, DesktopStore, local_tz_offset_secs};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, inline_label, segmented_control,
    status_label,
};

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::messages_timeline) fn render_schedule_proposal_card(
    app_state: &Entity<AppState>,
    id: &str,
    draft: &ScheduleProposalDraft,
    status: ScheduleProposalStatus,
    created_schedule_id: Option<&str>,
    created_schedule_runnable: Option<bool>,
    error: Option<&str>,
    tweaks_expanded: bool,
    revised: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let now_ms = Utc::now().timestamp_millis();
    let tz = local_tz_offset_secs();
    let trig_kind = trigger_kind_from_str(&draft.trigger_kind);
    let parsed_trig =
        DesktopStore::parse_draft_trigger(trig_kind, &draft.trigger_expr, now_ms, tz);
    let trigger_human = match &parsed_trig {
        Ok(trig) => format_schedule_trigger_label(trig, now_ms, tz, locale),
        Err(_) => draft.trigger_expr.clone(),
    };
    let preview_count = draft.max_runs.map_or(3, |m| (m as usize).min(3));
    let next_runs: Vec<String> = match &parsed_trig {
        Ok(trig) => preview_next_runs(trig, now_ms, tz, preview_count)
            .into_iter()
            .map(|ms| format_local_timestamp(ms, now_ms, tz))
            .collect(),
        Err(_) => Vec::new(),
    };
    let next_first = next_runs.first().cloned();
    let kind_lower = draft.trigger_kind.trim().to_ascii_lowercase();
    let kind_label = match kind_lower.as_str() {
        "once" => tr(locale, "Once", "单次"),
        "interval" => tr(locale, "Interval", "间隔"),
        "cron" => "Cron",
        other => other,
    };
    let trigger_tooltip = if next_runs.is_empty() {
        format!("{kind_label}: {}", draft.trigger_expr)
    } else {
        match locale {
            Locale::ZhCn => format!(
                "{kind_label}: {}\n后续触发：{}",
                draft.trigger_expr,
                next_runs.join(" · ")
            ),
            Locale::EnUs => format!(
                "{kind_label}: {}\nUpcoming: {}",
                draft.trigger_expr,
                next_runs.join(" · ")
            ),
        }
    };

    let (status_color, icon_bg, icon_fg, status_text) = match status {
        ScheduleProposalStatus::Pending => (
            palette.warning,
            palette.accent_soft,
            palette.accent,
            tr(locale, "Pending", "待确认"),
        ),
        ScheduleProposalStatus::Confirmed => (
            palette.success,
            palette.success_soft,
            palette.success,
            tr(locale, "Active", "已启用"),
        ),
        ScheduleProposalStatus::Cancelled => (
            palette.text_muted,
            palette.bg_row_hover,
            palette.text_muted,
            tr(locale, "Cancelled", "已取消"),
        ),
    };

    let session_label = if draft.reuse_current_thread {
        tr(locale, "This thread", "当前对话")
    } else {
        tr(locale, "New thread", "新建对话")
    };
    let mode_label = draft.work_mode.label_for(locale);

    let card_id_confirm = id.to_owned();
    let card_id_cancel = id.to_owned();
    let card_id_tweak = id.to_owned();
    let card_id_form = id.to_owned();
    let st_confirm = app_state.clone();
    let st_cancel = app_state.clone();
    let st_tweak = app_state.clone();
    let st_form = app_state.clone();
    let st_run = app_state.clone();
    let st_view = app_state.clone();
    let created_id_for_run = created_schedule_id.map(str::to_owned);

    let freq_presets: [(&str, &str, &str, &str); 6] = [
        ("weekday-930", tr(locale, "Weekdays 09:30", "工作日 09:30"), "cron", "30 9 * * 1-5"),
        ("daily-1000", tr(locale, "Daily 10:00", "每天 10:00"), "cron", "0 10 * * *"),
        ("every-30m", tr(locale, "Every 30m", "每 30 分钟"), "interval", "30m"),
        ("every-1h", tr(locale, "Every 1h", "每 1 小时"), "interval", "1h"),
        ("mon-1000", tr(locale, "Mon 10:00", "每周一 10:00"), "cron", "0 10 * * 1"),
        ("once-15m", tr(locale, "In 15m", "15 分钟后"), "once", "15m"),
    ];

    let is_pending = status == ScheduleProposalStatus::Pending;
    let is_confirmed = status == ScheduleProposalStatus::Confirmed;
    let cur_kind = draft.trigger_kind.clone();
    let cur_expr = draft.trigger_expr.clone();
    let cur_reuse = draft.reuse_current_thread;
    let cur_mode = draft.work_mode;
    let err_banner = error.map(str::to_owned).or_else(|| parsed_trig.err());
    let prompt_text = draft.prompt.trim().to_owned();
    let show_prompt = !prompt_text.is_empty() && prompt_text != draft.title.trim();

    let sep_dot = || {
        div()
            .text_size(palette.fonts.micro)
            .text_color(palette.text_muted.opacity(0.6))
            .child("·")
    };

    interaction_surface(palette)
        .id(ElementId::Name(format!("sched-prop-card-{id}").into()))
        .gap_3()
        .test_support()
        // 1. Crisp single-line header: tinted icon + title + quiet status indicator
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2p5()
                        .child(
                            div()
                                .size(px(28.0))
                                .flex_shrink_0()
                                .rounded_lg()
                                .bg(icon_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(if is_confirmed {
                                        LucideIcon::Check
                                    } else {
                                        LucideIcon::CalendarClock
                                    })
                                    .size(palette.icon(14.0))
                                    .text_color(icon_fg),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.body)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(draft.title.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .when(revised && is_pending, |row| {
                            row.child(
                                inline_label(
                                    tr(locale, "Updated", "已更新"),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .text_color(palette.accent),
                            )
                        })
                        .child(
                            div()
                                .id(ElementId::Name(format!("sched-prop-status-{id}").into()))
                                .child(status_label(status_text, status_color, status_color, palette))
                                .test_support(),
                        ),
                ),
        )
        // 2. Clean prompt body directly on the card (no extra inner box or redundant heading)
        .when(show_prompt, |card| {
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(38.0))
                    .text_size(palette.fonts.sm)
                    .line_height(gpui_kit::relative(1.55))
                    .text_color(palette.text_secondary)
                    .child(prompt_text),
            )
        })
        // 3. Compact scannable metadata strip (hover trigger for cron/next-3-runs detail)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .pl(px(38.0))
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("sched-prop-trig-{id}").into()))
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(palette.bg_sidebar)
                        .tooltip(move |window, cx| {
                            Tooltip::new(trigger_tooltip.clone()).build(window, cx)
                        })
                        .child(
                            Icon::new(LucideIcon::Clock)
                                .size(palette.icon(11.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            inline_label(trigger_human, palette.fonts.xs, palette)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary),
                        ),
                )
                .when_some(next_first.clone(), |row, next_str| {
                    row.child(sep_dot()).child(
                        inline_label(
                            match locale {
                                Locale::ZhCn => format!("下次 {next_str}"),
                                Locale::EnUs => format!("Next {next_str}"),
                            },
                            palette.fonts.xs,
                            palette,
                        )
                        .text_color(palette.text_muted),
                    )
                })
                .child(sep_dot())
                .child(
                    inline_label(session_label, palette.fonts.xs, palette)
                        .text_color(palette.text_muted),
                )
                .child(sep_dot())
                .child(
                    inline_label(mode_label, palette.fonts.xs, palette)
                        .text_color(palette.text_muted),
                )
                .when_some(draft.max_runs, |row, max| {
                    row.child(sep_dot()).child(
                        inline_label(
                            match locale {
                                Locale::ZhCn => format!("最多 {max} 次"),
                                Locale::EnUs => format!("Max {max}"),
                            },
                            palette.fonts.xs,
                            palette,
                        )
                        .text_color(palette.text_muted),
                    )
                }),
        )
        // 4. Optional lightweight inline tweaks (flat divider section, no heavy nested box)
        .when(is_pending && tweaks_expanded, |card| {
            let cid_base = id.to_owned();
            card.child(
                v_flex()
                    .id(ElementId::Name(format!("sched-prop-tweaks-body-{id}").into()))
                    .w_full()
                    .min_w_0()
                    .pt_2p5()
                    .gap_2()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .test_support()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .pr_1()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(locale, "Frequency", "频率")),
                            )
                            .children(freq_presets.into_iter().map(|(slug, label, k, expr)| {
                                let selected = cur_kind == k && cur_expr == expr;
                                let st = app_state.clone();
                                let cid = cid_base.clone();
                                action_button(
                                    ElementId::Name(format!("sched-prop-freq-{cid}-{slug}").into()),
                                    label,
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .when(selected, |b| {
                                    b.bg(palette.bg_row_active)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.accent)
                                })
                                .on_click(move |_, _, cx| {
                                    let cid = cid.clone();
                                    st.update(cx, |s, cx| {
                                        s.store.update_schedule_proposal_draft(&cid, |d| {
                                            d.trigger_kind = k.to_owned();
                                            d.trigger_expr = expr.to_owned();
                                        });
                                        cx.notify();
                                    });
                                })
                            })),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .pr_1()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(tr(locale, "Thread", "对话")),
                                    )
                                    .child({
                                        let st = app_state.clone();
                                        let cid = cid_base.clone();
                                        segmented_control(
                                            ElementId::Name(
                                                format!("sched-prop-session-seg-{cid}").into(),
                                            ),
                                            vec![
                                                SegmentedOption {
                                                    id: ElementId::Name(
                                                        format!("sched-prop-session-reuse-{cid}")
                                                            .into(),
                                                    ),
                                                    label: tr(
                                                        locale,
                                                        "This thread",
                                                        "当前对话",
                                                    )
                                                    .into(),
                                                    icon: None,
                                                },
                                                SegmentedOption {
                                                    id: ElementId::Name(
                                                        format!("sched-prop-session-new-{cid}")
                                                            .into(),
                                                    ),
                                                    label: tr(
                                                        locale,
                                                        "New thread",
                                                        "新建对话",
                                                    )
                                                    .into(),
                                                    icon: None,
                                                },
                                            ],
                                            if cur_reuse { 0 } else { 1 },
                                            ControlSize::Compact,
                                            palette,
                                            move |idx, _, cx| {
                                                let cid = cid.clone();
                                                st.update(cx, |s, cx| {
                                                    s.store.update_schedule_proposal_draft(
                                                        &cid,
                                                        |d| {
                                                            d.reuse_current_thread = idx == 0;
                                                        },
                                                    );
                                                    cx.notify();
                                                });
                                            },
                                        )
                                    })
                                    .child(sep_dot())
                                    .child({
                                        let st = app_state.clone();
                                        let cid = cid_base.clone();
                                        let selected_idx = WorkMode::ALL
                                            .iter()
                                            .position(|&wm| wm == cur_mode)
                                            .unwrap_or(0);
                                        let options = WorkMode::ALL
                                            .into_iter()
                                            .map(|wm| SegmentedOption {
                                                id: ElementId::Name(
                                                    format!("sched-prop-mode-{cid}-{wm:?}").into(),
                                                ),
                                                label: wm.label_for(locale).into(),
                                                icon: None,
                                            })
                                            .collect();
                                        segmented_control(
                                            ElementId::Name(
                                                format!("sched-prop-mode-seg-{cid}").into(),
                                            ),
                                            options,
                                            selected_idx,
                                            ControlSize::Compact,
                                            palette,
                                            move |idx, _, cx| {
                                                if let Some(&wm) = WorkMode::ALL.get(idx) {
                                                    let cid = cid.clone();
                                                    st.update(cx, |s, cx| {
                                                        s.store.update_schedule_proposal_draft(
                                                            &cid,
                                                            |d| {
                                                                d.work_mode = wm;
                                                            },
                                                        );
                                                        cx.notify();
                                                    });
                                                }
                                            },
                                        )
                                    }),
                            )
                            .child(
                                action_button(
                                    ElementId::Name(format!("sched-prop-open-form-{id}").into()),
                                    tr(locale, "Advanced form…", "高级表单…"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let cid = card_id_form.clone();
                                    st_form.update(cx, |s, cx| {
                                        s.store.open_schedule_proposal_in_editor(&cid);
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
        })
        .when_some(err_banner, |card, msg| {
            card.child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded_lg()
                    .bg(palette.danger_soft)
                    .text_size(palette.fonts.xs)
                    .text_color(palette.danger)
                    .child(msg),
            )
        })
        // 5. Minimal divider footer
        .when(is_pending, |card| {
            card.child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_2p5()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                action_button(
                                    ElementId::Name(format!("sched-prop-cancel-{id}").into()),
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let cid = card_id_cancel.clone();
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.cancel_schedule_proposal(&cid);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    ElementId::Name(format!("sched-prop-tweak-{id}").into()),
                                    if tweaks_expanded {
                                        tr(locale, "Hide options", "收起选项")
                                    } else {
                                        tr(locale, "Adjust", "微调")
                                    },
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let cid = card_id_tweak.clone();
                                    st_tweak.update(cx, |s, cx| {
                                        s.store.toggle_schedule_proposal_tweaks(&cid);
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("sched-prop-confirm-{id}").into()),
                            tr(locale, "Enable schedule", "启用定时任务"),
                            ControlTone::Primary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Check))
                        .on_click(move |_, _, cx| {
                            let cid = card_id_confirm.clone();
                            st_confirm.update(cx, |s, cx| {
                                s.confirm_schedule_proposal_live(cid, cx);
                            });
                        }),
                    ),
            )
        })
        .when(is_confirmed, |card| {
            card.child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .pt_2p5()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .when_some(
                        created_id_for_run.zip(created_schedule_runnable),
                        |row, (sid, runnable)| {
                            row.child(
                                action_button(
                                    ElementId::Name(format!("sched-prop-run-{id}").into()),
                                    tr(locale, "Run now", "试跑"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Play))
                                .disabled(!runnable)
                                .on_click(move |_, _, cx| {
                                    let target = sid.clone();
                                    st_run.update(cx, |s, cx| {
                                        s.run_schedule_now_live(target, cx);
                                    });
                                }),
                            )
                        },
                    )
                    .child(
                        action_button(
                            ElementId::Name(format!("sched-prop-view-{id}").into()),
                            tr(locale, "All schedules", "全部定时任务"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_view.update(cx, |s, cx| {
                                s.store.open_schedules_page();
                                s.refresh_schedules_from_daemon(cx);
                                cx.notify();
                            });
                        }),
                    ),
            )
        })
}
