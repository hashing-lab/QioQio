//! Collapsible Mission Queue & Cloud Web Worker sub-section inside the floating Summary Card.
//!
//! Automatically renders nothing when both `active_mission_snapshot` is `None` and
//! `cloud_worker_tasks` is empty so the workspace stays clean for standard sessions.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, DesktopStore, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};
use crate::ui::motion;

use super::SummaryRowBudget;
use super::mission_queue_rows::{render_budget_meter, render_cloud_tasks_subblock, render_unit_row};
use super::sections::collapsible_section_header_row;

pub(super) fn ensure_mission_steer_input(
    store: &mut DesktopStore,
    app_state: &Entity<AppState>,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    if let Some((ref inp, _)) = store.mission_steer_input {
        return inp.clone();
    }
    let input = cx.new(|cx| {
        InputState::new(window, cx).placeholder(tr(
            locale,
            "Steer directive and press Enter...",
            "输入纠偏指令并回车…",
        ))
    });
    let st_sub = app_state.clone();
    let sub = window.subscribe(&input, cx, move |inp, ev: &InputEvent, window, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            let msg = inp.read(cx).value().to_string();
            if !msg.trim().is_empty() {
                let target = st_sub.read(cx).store.summary_expand.mission_steer_unit_id.clone();
                let mid = st_sub
                    .read(cx)
                    .store
                    .active_mission_snapshot
                    .as_ref()
                    .and_then(|m| m.mission_id.clone());
                if let (Some(mission_id), Some(unit_id)) = (mid, target) {
                    st_sub.update(cx, |s, cx| {
                        s.steer_mission_unit(mission_id, unit_id, msg, cx);
                    });
                    inp.update(cx, |i, cx| i.set_value("", window, cx));
                }
            }
        }
    });
    store.mission_steer_input = Some((input.clone(), sub));
    input
}

pub(super) fn render_mission_queue_section(
    app_state: &Entity<AppState>,
    budget: SummaryRowBudget,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    if !store.config.summary_sections.mission_queue {
        return None;
    }
    let mission_opt = store.active_mission_snapshot.clone();
    let cloud_tasks = store.cloud_worker_tasks.clone();
    if mission_opt.is_none() && cloud_tasks.is_empty() {
        return None;
    }

    let collapsed = store.summary_expand.mission_queue_collapsed;
    let expanded = store.summary_expand.mission_queue_expanded;
    let steer_unit_id = store.summary_expand.mission_steer_unit_id.clone();
    let steer_input = store
        .mission_steer_input
        .as_ref()
        .map(|(inp, _)| inp.clone());

    let slots_badge = mission_opt
        .as_ref()
        .map(|m| format!("{}/{}", m.active_slots, m.max_slots))
        .or_else(|| Some(cloud_tasks.len().to_string()));

    let mut sec = v_flex()
        .id("summary-sec-mission-queue")
        .w_full()
        .min_w_0()
        .gap_1()
        .child(collapsible_section_header_row(
            "summary-sec-mission-queue-toggle",
            SummarySectionKind::MissionQueue,
            collapsed,
            LucideIcon::Workflow,
            tr(locale, "Mission queue", "任务队列"),
            slots_badge,
            None,
            app_state,
            locale,
            palette,
        ));

    if !collapsed {
        let mut body = v_flex().w_full().min_w_0().gap_1();

        if let Some(ref mission) = mission_opt {
            body = body.child(render_budget_meter(app_state, mission, locale, palette));

            let counts_parts: [String; 4] = match locale {
                Locale::EnUs => [
                    format!("{} running", mission.active_slots),
                    format!("{} queued", mission.queued_count),
                    format!("{} stalled", mission.stalled_count),
                    format!("{} done", mission.completed_count),
                ],
                Locale::ZhCn => [
                    format!("{} 运行中", mission.active_slots),
                    format!("{} 排队", mission.queued_count),
                    format!("{} 挂起", mission.stalled_count),
                    format!("{} 完成", mission.completed_count),
                ],
            };
            body = body.child(
                h_flex()
                    .id("mission-status-counts")
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_0p5()
                    .px_2()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .children(counts_parts.into_iter().map(|part| div().child(part)))
                    .test_support(),
            );

            let total_units = mission.units.len();
            let limit = if expanded {
                budget.expanded_limit.min(total_units)
            } else {
                budget.preview_limit.min(total_units)
            };
            for unit in mission.units.iter().take(limit) {
                let steering_here = steer_unit_id.as_deref() == Some(unit.unit_id.as_str());
                body = body.child(render_unit_row(
                    app_state,
                    mission.mission_id.as_deref(),
                    unit,
                    steering_here,
                    steer_input.as_ref(),
                    locale,
                    palette,
                ));
            }

            if total_units > budget.preview_limit {
                let st_more = app_state.clone();
                let hidden = total_units.saturating_sub(budget.preview_limit);
                let still_capped = expanded && total_units > limit;
                let overflow_count = total_units.saturating_sub(limit);
                body = body.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .pl(px(26.0))
                        .pr_2()
                        .py_0p5()
                        .child(
                            div()
                                .id("sum-mission-expand-toggle")
                                .cursor_pointer()
                                .rounded_sm()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .hover(|s| s.text_color(palette.text_primary))
                                .on_click(move |_, _, cx| {
                                    st_more.update(cx, |s, cx| {
                                        s.store
                                            .summary_expand
                                            .toggle_section_expanded(SummarySectionKind::MissionQueue);
                                        cx.notify();
                                    });
                                })
                                .child(if expanded {
                                    tr(locale, "Collapse", "收起").to_owned()
                                } else {
                                    match locale {
                                        Locale::EnUs => format!("Expand {hidden} more"),
                                        Locale::ZhCn => format!("展开其余 {hidden} 项"),
                                    }
                                })
                                .test_support(),
                        )
                        .when(still_capped, |row| {
                            row.child(
                                div()
                                    .id("sum-mission-overflow-count")
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::EnUs => format!("+{overflow_count} more"),
                                        Locale::ZhCn => format!("另有 {overflow_count} 项"),
                                    })
                                    .test_support(),
                            )
                        }),
                );
            }
        }

        if !cloud_tasks.is_empty() {
            body = body.child(render_cloud_tasks_subblock(
                app_state,
                &cloud_tasks,
                locale,
                palette,
            ));
        }

        let st_assets = app_state.clone();
        let st_facts = app_state.clone();
        body = body.child(
            h_flex()
                .id("mission-quick-jumps")
                .w_full()
                .px_1()
                .pt_0p5()
                .gap_1()
                .items_center()
                .child(
                    action_button(
                        "mission-jump-assets",
                        tr(locale, "Assets", "资产"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Database))
                    .on_click(move |_, _, cx| {
                        st_assets.update(cx, |s, cx| {
                            s.store.summary_expand.narrow_overlay_expanded = false;
                            s.store.open_assets_explorer(0.0);
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "mission-jump-fact-cloud",
                        tr(locale, "Fact Cloud", "事实云"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Globe))
                    .on_click(move |_, _, cx| {
                        st_facts.update(cx, |s, cx| {
                            s.store.summary_expand.narrow_overlay_expanded = false;
                            s.open_fact_cloud_explorer_live(0.0, cx);
                            cx.notify();
                        });
                    }),
                )
                .test_support(),
        );

        sec = sec.child(motion::animate_expand_reveal(
            body,
            ElementId::Name(format!("anim-sum-mission-body-{expanded}").into()),
        ));
    }

    Some(sec.test_support().into_any_element())
}
