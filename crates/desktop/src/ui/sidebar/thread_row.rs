use std::time::Duration;

use gpui_kit::component::text::Text;

use super::thread_context_menu::{build_batch_thread_menu, build_thread_context_menu, open_thread_copy_menu};
use super::*;
use crate::ui::thread_confirmation::{ThreadAction, request_thread_action};

const THREAD_DETAILS_HOVER_DELAY: Duration = Duration::from_millis(950);

/// Compact sidebar timestamp strictly in compact English (`now`, `25m`, `3h`, `1d`, `8d`)
/// across all UI locales so narrow sidebar rows stay uniform and preserve title width.
pub(crate) fn format_sidebar_age(last_activity_ms: i64, raw: &str, _locale: Locale) -> SharedString {
    if last_activity_ms > 0 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let secs = ((now_ms - last_activity_ms).max(0)) / 1000;
        if secs < 60 {
            return "now".into();
        }
        let mins = secs / 60;
        if mins < 60 {
            return format!("{mins}m").into();
        }
        let hours = mins / 60;
        if hours < 24 {
            return format!("{hours}h").into();
        }
        let days = hours / 24;
        return format!("{days}d").into();
    }
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "" | "now" | "just now" | "刚刚" => "now".into(),
        "yesterday" | "昨天" => "1d".into(),
        _ => trimmed.to_owned().into(),
    }
}

pub(super) fn format_tooltip_age(last_activity_ms: i64, raw: &str, locale: Locale) -> String {
    if last_activity_ms > 0 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let secs = ((now_ms - last_activity_ms).max(0)) / 1000;
        if secs < 60 {
            return tr(locale, "just now", "刚刚").to_owned();
        }
        let mins = secs / 60;
        if mins < 60 {
            return match locale {
                Locale::ZhCn => format!("{mins} 分钟前"),
                Locale::EnUs => format!("{mins}m ago"),
            };
        }
        let hours = mins / 60;
        if hours < 24 {
            return match locale {
                Locale::ZhCn => format!("{hours} 小时前"),
                Locale::EnUs => format!("{hours}h ago"),
            };
        }
        let days = hours / 24;
        if days == 1 {
            return tr(locale, "Yesterday", "昨天").to_owned();
        }
        return match locale {
            Locale::ZhCn => format!("{days} 天前"),
            Locale::EnUs => format!("{days}d ago"),
        };
    }
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.is_empty() || lower == "now" || lower == "just now" || trimmed == "刚刚" {
        return tr(locale, "just now", "刚刚").to_owned();
    }
    if lower == "yesterday" || trimmed == "昨天" {
        return tr(locale, "Yesterday", "昨天").to_owned();
    }
    if locale == Locale::ZhCn {
        if let Some(num) = lower.strip_suffix('m').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 分钟前");
        }
        if let Some(num) = lower.strip_suffix('h').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 小时前");
        }
        if let Some(num) = lower.strip_suffix('d').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 天前");
        }
    }
    trimmed.to_owned()
}

/// Borderless thread row without heavy borders:
/// `[title (+ optional muted project subtitle)] [15px Agent icon + 4px gap + 28px time / hover ···]`
#[allow(clippy::too_many_arguments)]
pub(super) fn render_orca_thread_row(
    app_state: &Entity<AppState>,
    show_hover_details: bool,
    reduce_motion: bool,
    rows: &SidebarRows,
    thread: &Thread,
    disambiguated_title: Option<&str>,
    agent_backend: AgentBackend,
    project: Option<&Project>,
    is_active: bool,
    show_project_subtitle: bool,
    indented: bool,
    prefix: &str,
    timeline_scroll_y: f32,
    density: UiDensity,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let is_multi_selected = rows.register(&thread.id);
    let rows_for_click = rows.clone();
    let rows_for_context = rows.clone();
    let tid = thread.id.clone();
    let tid_mid = thread.id.clone();
    let tid_ctx = thread.id.clone();
    let tid_archive_btn = thread.id.clone();
    let tid_more_stop = thread.id.clone();
    let tid_more_pin = thread.id.clone();
    let tid_more_rename = thread.id.clone();
    let tid_more_retitle = thread.id.clone();
    let tid_more_modules = thread.id.clone();
    let tid_more_trace = thread.id.clone();
    let tid_more_archive = thread.id.clone();
    let tid_more_del = thread.id.clone();
    let (sidebar_rename_active, has_completed_turns, schedule_hint, pending_wait_status) = {
        let store = &app_state.read(cx).store;
        let renaming = store.thread_rename.as_ref().and_then(|r| {
            (r.thread_id == thread.id
                && matches!(
                    &r.surface,
                    crate::state::ThreadRenameSurface::Sidebar { prefix: p } if p == prefix
                ))
            .then(|| (r.seed.clone(), r.generation))
        });
        let has_turns = store.timelines.get(&thread.id).is_some_and(|tl| {
            tl.iter().any(|it| {
                matches!(
                    it,
                    crate::domain::TimelineItem::AssistantTurn {
                        is_streaming: false,
                        ..
                    }
                )
            })
        });
        let bound = store.schedules_bound_to_thread(&thread.id);
        let sched_hint = if bound.is_empty() {
            String::new()
        } else if bound.len() == 1 {
            let s = bound[0];
            let state_lbl = if s.enabled {
                tr(locale, "enabled", "已启用")
            } else {
                tr(locale, "paused", "已暂停")
            };
            match locale {
                Locale::ZhCn => format!("\n定时计划：{}（{state_lbl}）", s.title),
                Locale::EnUs => format!("\nSchedule: {} ({state_lbl})", s.title),
            }
        } else {
            let active_n = bound.iter().filter(|s| s.enabled).count();
            match locale {
                Locale::ZhCn => format!("\n定时计划：{} 条（{active_n} 条已启用）", bound.len()),
                Locale::EnUs => format!("\nSchedules: {} ({active_n} enabled)", bound.len()),
            }
        };
        let pending_wait = (thread.status != crate::domain::SessionStatus::Error)
            .then(|| store.pending_interaction_status(&thread.id))
            .flatten();
        (renaming, has_turns, sched_hint, pending_wait)
    };
    let effective_status = pending_wait_status.unwrap_or(thread.status);
    let session_mod_overrides = thread.module_overrides.len();
    let title_copy = thread.display_title(locale).to_owned();
    let is_pinned = thread.pinned;
    let is_archived = thread.archived;
    let is_working = thread.status.is_active_work();
    let room_member_count = thread.room_participants().len();
    let is_room_thread = thread.is_multi_agent_room() && room_member_count > 1;
    let st_sel = app_state.clone();
    let st_mid = app_state.clone();
    let st_archive_btn = app_state.clone();
    let st_ctx = app_state.clone();
    let st_more = app_state.clone();

    let agent_name = agent_backend.display_name();
    let status_label = if thread.resume_pending && !thread.status.is_active_work() {
        tr(locale, "Interrupted by restart — resumable", "因重启中断，可续跑")
    } else {
        match effective_status {
            crate::domain::SessionStatus::PendingApproval => tr(locale, "Waiting for your approval", "正在等你审批"),
            crate::domain::SessionStatus::WaitingUserInput => tr(locale, "Waiting for your input", "正在等你输入"),
            crate::domain::SessionStatus::PlanReview => tr(locale, "Waiting for you to confirm the plan", "正在等你确认计划"),
            status => status.label_for(locale),
        }
    };
    let age_display = format_sidebar_age(thread.last_activity_ms, &thread.updated_at, locale);
    let age_tooltip = format_tooltip_age(thread.last_activity_ms, &thread.updated_at, locale);
    let proj_name = project
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "General", "普通会话").into());
    let strategy = thread.workspace_strategy.short_badge_for(locale);
    let diff_hint = if thread.diff_added > 0 || thread.diff_removed > 0 {
        format!(" · +{} -{}", thread.diff_added, thread.diff_removed)
    } else {
        String::new()
    };
    let room_hint = if is_room_thread {
        match locale {
            Locale::EnUs => format!(" · {room_member_count} agents"),
            Locale::ZhCn => format!(" · {room_member_count} 个协作成员"),
        }
    } else {
        String::new()
    };
    let tooltip_text = format!(
        "{title_copy}\n{agent_name}{room_hint} · {status_label} · {age_tooltip}\n{proj_name} · {strategy}{diff_hint}{schedule_hint}"
    );

    let row_group: SharedString = format!("wb-card-grp-{prefix}-{}", thread.id).into();
    let pal_more = *palette;
    let prefix_owned = prefix.to_string();
    let prefix_for_ctx = prefix_owned.clone();

    let base_row_h = match (density, show_project_subtitle) {
        (UiDensity::Comfortable, true) => 44.0,
        (UiDensity::Compact, true) => 38.0,
        (UiDensity::Comfortable, false) => 32.0,
        (UiDensity::Compact, false) => 28.0,
    };
    let row_scale = 1.0 + (palette.ui_scale - (16.0 / 14.0)).max(0.0) * 0.95;
    let row_h = (base_row_h * row_scale).round();
    let status_dot = crate::ui::brand_icons::render_sidebar_session_status_dot(
        effective_status,
        format!("wb-status-{prefix}-{}", thread.id).into(),
        reduce_motion,
        if is_active {
            palette.bg_row_active
        } else {
            palette.bg_sidebar
        },
        palette,
    )
    .or_else(|| {
        (thread.resume_pending && !thread.status.is_active_work()).then(|| {
            div()
                .id(ElementId::Name(
                    format!("wb-resume-dot-{prefix}-{}", thread.id).into(),
                ))
                .w(px(14.0))
                .h(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(LucideIcon::RotateCcw)
                        .size(palette.icon(11.5))
                        .text_color(palette.warning),
                )
                .test_support()
                .into_any_element()
        })
    });
    // Idle/completed rows reserve ONLY the age/actions slot (zero static agent icon clutter);
    // active/attention/error rows prepend a compact 14px semantic status dot that stays visible on hover.
    let age_slot_w = (30.0 * palette.ui_scale).round().max(46.0);
    let right_slot_w = if status_dot.is_some() {
        14.0 + 4.0 + age_slot_w
    } else {
        age_slot_w
    };

    let more_popover = FloatingPopover::new(ElementId::Name(
        format!("wb-more-pop-{prefix}-{}", thread.id).into(),
    ))
    .placement(Placement::Bottom)
    .align(Align::End)
    .offset(px(4.0))
    .trigger(
        row_icon_button(
            ElementId::Name(format!("wb-more-{prefix}-{}", thread.id).into()),
            LucideIcon::Ellipsis,
            ControlSize::Compact,
            palette,
            cx,
        )
        .w(px(22.0))
        .h(px(22.0)),
    )
    .content(move |_, _, cx| {
        let pop = cx.entity();
        let pop_rename = pop.clone();
        let pop_retitle = pop.clone();
        let pop_mod = pop.clone();
        let pop_trace = pop.clone();
        let pop_stop = pop.clone();
        let pop_arch = pop.clone();
        let pop_copy = pop.clone();
        let pop_del = pop.clone();
        let st_p = st_more.clone();
        let st_rn = st_more.clone();
        let st_rt = st_more.clone();
        let st_m = st_more.clone();
        let st_t = st_more.clone();
        let st_s = st_more.clone();
        let st_a = st_more.clone();
        let st_c = st_more.clone();
        let st_d = st_more.clone();
        let id_p = tid_more_pin.clone();
        let id_rn = tid_more_rename.clone();
        let id_rt = tid_more_retitle.clone();
        let id_m = tid_more_modules.clone();
        let id_t = tid_more_trace.clone();
        let id_s = tid_more_stop.clone();
        let id_a = tid_more_archive.clone();
        let id_c = tid_more_del.clone();
        let id_d = tid_more_del.clone();
        let prefix_for_rename = prefix_owned.clone();
        let anim_id = ElementId::Name(format!("anim-wb-more-{prefix_owned}-{id_p}").into());

        motion::animate_popover(
            style_floating_bubble(
                v_flex()
                    .min_w(px(140.0))
                    .p(px(FLOATING_BUBBLE_PADDING))
                    .gap(px(2.0))
                    .when(!is_archived, |col| {
                        col.child(
                            h_flex()
                                .id(ElementId::Name(format!("wb-act-pin-{id_p}").into()))
                                .cursor_pointer()
                                .min_h(pal_more.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(pal_more.action_hover()))
                                .active(|s| s.bg(pal_more.bg_row_active))
                                .on_click(move |_, window, cx| {
                                    let id = id_p.clone();
                                    st_p.update(cx, |s, cx| {
                                        s.store.toggle_pin_thread(&id);
                                        cx.notify();
                                    });
                                    pop.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::Pin)
                                        .size(pal_more.icon(14.0))
                                        .text_color(pal_more.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(pal_more.fonts.xs)
                                        .text_color(pal_more.text_primary)
                                        .child(if is_pinned {
                                            tr(locale, "Unpin", "取消置顶")
                                        } else {
                                            tr(locale, "Pin", "置顶")
                                        }),
                                )
                                .test_support(),
                        )
                    })
                    .when(is_working, |col| {
                        col.child(
                            h_flex()
                                .id(ElementId::Name(format!("wb-act-stop-{id_s}").into()))
                                .cursor_pointer()
                                .min_h(pal_more.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(pal_more.action_hover()))
                                .active(|s| s.bg(pal_more.bg_row_active))
                                .on_click(move |_, window, cx| {
                                    let id = id_s.clone();
                                    st_s.update(cx, |s, cx| {
                                        s.store.stop_thread(&id);
                                        cx.notify();
                                    });
                                    pop_stop.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::Pause)
                                        .size(pal_more.icon(14.0))
                                        .text_color(pal_more.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(pal_more.fonts.xs)
                                        .text_color(pal_more.text_primary)
                                        .child(tr(locale, "Stop", "停止")),
                                ),
                        )
                    })
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wb-act-rename-{id_rn}").into()))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.action_hover()))
                            .active(|s| s.bg(pal_more.bg_row_active))
                            .on_click(move |_, window, cx| {
                                let id = id_rn.clone();
                                let pref = prefix_for_rename.clone();
                                st_rn.update(cx, |s, cx| {
                                    s.store.start_renaming_thread(
                                        &id,
                                        crate::state::ThreadRenameSurface::Sidebar { prefix: pref },
                                    );
                                    cx.notify();
                                });
                                pop_rename.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                Icon::new(LucideIcon::Pencil)
                                    .size(pal_more.icon(14.0))
                                    .text_color(pal_more.text_secondary),
                            )
                            .child(
                                div()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.text_primary)
                                    .child(tr(locale, "Rename", "重命名")),
                            )
                            .test_support(),
                    )
                    .when(has_completed_turns && !is_archived, |col| {
                        col.child(
                            h_flex()
                                .id(ElementId::Name(format!("wb-act-retitle-{id_rt}").into()))
                                .cursor_pointer()
                                .min_h(pal_more.controls.compact_h)
                                .px(px(9.0))
                                .py(px(4.5))
                                .gap(px(9.0))
                                .items_center()
                                .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(|s| s.bg(pal_more.action_hover()))
                                .active(|s| s.bg(pal_more.bg_row_active))
                                .on_click(move |_, window, cx| {
                                    let id = id_rt.clone();
                                    st_rt.update(cx, |s, cx| {
                                        s.schedule_auto_thread_title(&id, true, cx);
                                        cx.notify();
                                    });
                                    pop_retitle.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    Icon::new(LucideIcon::RefreshCw)
                                        .size(pal_more.icon(14.0))
                                        .text_color(pal_more.text_secondary),
                                )
                                .child(
                                    div()
                                        .text_size(pal_more.fonts.xs)
                                        .text_color(pal_more.text_primary)
                                        .child(tr(locale, "Regenerate title", "重新生成标题")),
                                )
                                .test_support(),
                        )
                    })
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wb-act-modules-{id_m}").into()))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.action_hover()))
                            .active(|s| s.bg(pal_more.bg_row_active))
                            .on_click(move |_, window, cx| {
                                let id = id_m.clone();
                                st_m.update(cx, |s, cx| {
                                    s.store.open_modules_popup_for_session(id);
                                    cx.notify();
                                });
                                pop_mod.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                Icon::new(LucideIcon::Blocks)
                                    .size(pal_more.icon(14.0))
                                    .text_color(pal_more.text_secondary),
                            )
                            .child(
                                div()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.text_primary)
                                    .child(match (locale, session_mod_overrides) {
                                        (Locale::ZhCn, 0) => "模块配置…".to_owned(),
                                        (Locale::ZhCn, n) => format!("模块配置 ({n})…"),
                                        (Locale::EnUs, 0) => "Modules…".to_owned(),
                                        (Locale::EnUs, n) => format!("Modules ({n})…"),
                                    }),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wb-act-trace-{id_t}").into()))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.action_hover()))
                            .active(|s| s.bg(pal_more.bg_row_active))
                            .on_click(move |_, window, cx| {
                                let id = id_t.clone();
                                st_t.update(cx, |s, cx| {
                                    s.open_call_trace_live(id, Some(timeline_scroll_y), cx);
                                });
                                pop_trace.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                Icon::new(LucideIcon::Activity)
                                    .size(pal_more.icon(14.0))
                                    .text_color(pal_more.text_secondary),
                            )
                            .child(
                                div()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.text_primary)
                                    .child(tr(locale, "View call trace", "查看调用轨迹")),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id(ElementId::Name(
                                format!("wb-more-copy-{prefix_owned}-{id_c}").into(),
                            ))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.action_hover()))
                            .active(|s| s.bg(pal_more.bg_row_active))
                            .on_click(move |_, window, cx| {
                                let pos = window.mouse_position();
                                pop_copy.update(cx, |p, cx| p.dismiss(window, cx));
                                open_thread_copy_menu(&st_c, &id_c, pos, locale, window, cx);
                            })
                            .child(
                                Icon::new(LucideIcon::Copy)
                                    .size(pal_more.icon(14.0))
                                    .text_color(pal_more.text_secondary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.text_primary)
                                    .child(tr(locale, "Copy…", "复制…")),
                            ),
                    )
                    .child(bubble_divider(&pal_more))
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("wb-act-archive-{id_a}").into()))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.action_hover()))
                            .active(|s| s.bg(pal_more.bg_row_active))
                            .on_click(move |_, window, cx| {
                                let id = id_a.clone();
                                pop_arch.update(cx, |p, cx| p.dismiss(window, cx));
                                if is_archived {
                                    st_a.update(cx, |s, cx| {
                                        s.store.unarchive_thread(&id);
                                        cx.notify();
                                    });
                                } else {
                                    request_thread_action(&st_a, &id, ThreadAction::Archive, pal_more, window, cx);
                                }
                            })
                            .child(
                                Icon::new(if is_archived {
                                    LucideIcon::ArchiveRestore
                                } else {
                                    LucideIcon::Archive
                                })
                                .size(pal_more.icon(14.0))
                                .text_color(pal_more.text_secondary),
                            )
                            .child(
                                div()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.text_primary)
                                    .child(if is_archived {
                                        tr(locale, "Unarchive", "取消归档")
                                    } else {
                                        tr(locale, "Archive", "归档")
                                    }),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id(ElementId::Name(
                                format!("wb-more-del-{prefix_owned}-{id_d}").into(),
                            ))
                            .cursor_pointer()
                            .min_h(pal_more.controls.compact_h)
                            .px(px(9.0))
                            .py(px(4.5))
                            .gap(px(9.0))
                            .items_center()
                            .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                            .hover(|s| s.bg(pal_more.danger_soft))
                            .active(|s| s.bg(pal_more.danger.opacity(0.20)))
                            .on_click(move |_, window, cx| {
                                let id = id_d.clone();
                                pop_del.update(cx, |p, cx| p.dismiss(window, cx));
                                request_thread_action(&st_d, &id, ThreadAction::Delete, pal_more, window, cx);
                            })
                            .child(
                                Icon::new(LucideIcon::Trash)
                                    .size(pal_more.icon(14.0))
                                    .text_color(pal_more.danger),
                            )
                            .child(
                                div()
                                    .text_size(pal_more.fonts.xs)
                                    .text_color(pal_more.danger)
                                    .child(tr(locale, "Delete", "删除")),
                            ),
                    ),
                &pal_more,
            ),
            anim_id,
        )
    });

    let hover_actions = h_flex()
        .items_center()
        .justify_end()
        .gap(px(2.0))
        .child(
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    row_icon_button(
                        ElementId::Name(format!("wb-archive-{prefix}-{}", thread.id).into()),
                        if is_archived {
                            LucideIcon::ArchiveRestore
                        } else {
                            LucideIcon::Archive
                        },
                        ControlSize::Compact,
                        palette,
                        cx,
                    )
                    .w(px(22.0))
                    .h(px(22.0))
                    .tooltip(if is_archived {
                        tr(locale, "Unarchive", "取消归档")
                    } else {
                        tr(locale, "Archive", "归档")
                    })
                    .on_click(move |_, window, cx| {
                        if is_archived {
                            st_archive_btn.update(cx, |s, cx| {
                                s.store.unarchive_thread(&tid_archive_btn);
                                cx.notify();
                            });
                        } else {
                            request_thread_action(
                                &st_archive_btn,
                                &tid_archive_btn,
                                ThreadAction::Archive,
                                pal_more,
                                window,
                                cx,
                            );
                        }
                    }),
                ),
        )
        .child(more_popover);

    let age_label = div()
        .id(ElementId::Name(format!("wb-age-{prefix}-{}", thread.id).into()))
        .whitespace_nowrap()
        .text_size(palette.fonts.micro)
        .text_color(palette.text_muted.opacity(0.75))
        .child(age_display)
        .test_support();

    let overlay_bg = if is_active || is_multi_selected {
        palette.bg_row_active
    } else {
        palette.bg_row_hover
    };

    // Idle/completed rows size their resting right slot strictly to the compact age width (reclaiming
    // ~20px for titles) and reveal `[Archive] [···]` in an opaque hover overlay flush on the right.
    // Active/attention/error rows preserve a steady `[dot] + [46px swap slot]` so the status badge
    // never shifts or collides with hover actions.
    let (right_slot, idle_hover_overlay): (AnyElement, Option<AnyElement>) =
        if let Some(dot) = status_dot {
            let slot = h_flex()
                .w(px(right_slot_w))
                .h(px(24.0))
                .flex_shrink_0()
                .items_center()
                .justify_end()
                .gap(px(4.0))
                .child(dot)
                .child(
                    div()
                        .relative()
                        .w(px(age_slot_w))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(
                            div()
                                .w_full()
                                .group_hover(row_group.clone(), |s| s.opacity(0.0))
                                .flex()
                                .items_center()
                                .justify_end()
                                .child(age_label),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .opacity(0.0)
                                .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                .child(hover_actions),
                        ),
                )
                .into_any_element();
            (slot, None)
        } else {
            let slot = div()
                .h(px(24.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .group_hover(row_group.clone(), |s| s.opacity(0.0))
                .child(age_label)
                .into_any_element();
            let overlay = h_flex()
                .absolute()
                .right(px(6.0))
                .top_0()
                .bottom_0()
                .pl(px(10.0))
                .pr(px(4.0))
                .rounded_r(palette.controls.radius_md)
                .items_center()
                .justify_end()
                .bg(overlay_bg)
                .opacity(0.0)
                .group_hover(row_group.clone(), |s| s.opacity(1.0))
                .child(hover_actions)
                .into_any_element();
            (slot, Some(overlay))
        };

    h_flex()
        .id(ElementId::Name(format!("wb-card-{prefix}-{}", thread.id).into()))
        .relative()
        .role(gpui_kit::Role::ListItem)
        .aria_label(title_copy.clone())
        .aria_description(format!("{agent_name} · {status_label}"))
        .aria_selected(is_multi_selected || is_active)
        .group(row_group.clone())
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .h(px(row_h))
        .overflow_hidden()
        .pl(if indented { px(31.0) } else { px(10.0) })
        .pr(px(10.0))
        .py(px(4.0))
        .gap_1p5()
        .items_center()
        .rounded(palette.controls.radius_md)
        .bg(if is_active {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| {
            if is_active || is_multi_selected {
                s
            } else {
                s.bg(palette.bg_row_hover)
            }
        })
        // Dropping the builder also clears an already visible or pending GPUI tooltip.
        .when(show_hover_details && !is_multi_selected, |row| {
            row.tooltip_show_delay(THREAD_DETAILS_HOVER_DELAY)
                .tooltip(move |window, cx| {
                    let details = tooltip_text.clone();
                    Tooltip::element(move |_, _| {
                        div()
                            .id("sidebar-thread-hover-details")
                            .child(Text::from(details.clone()))
                            .test_support()
                    })
                    .build(window, cx)
                })
        })
        .on_click(move |event, _, cx| {
            st_sel.update(cx, |s, cx| {
                let current = s.store.active_thread_id.as_deref();
                let is_range = event.modifiers().shift
                    && s.store.sidebar_selection.select_range(&rows_for_click.order(), current, &tid);
                if !is_range {
                    s.store.sidebar_selection.set_anchor(&tid);
                    s.store.select_thread(&tid);
                    if s.store.right_dock_open
                        || s.store.remote_ssh_target_for_thread(&tid).is_some()
                    {
                        s.refresh_live_git_diff(cx);
                    }
                }
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
            let id = tid_mid.clone();
            st_mid.update(cx, |s, cx| {
                s.store.toggle_pin_thread(&id);
                cx.notify();
            });
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .justify_center()
                .gap(px(2.0))
                .child({
                    if let Some((seed, generation)) = sidebar_rename_active {
                        crate::ui::chat_header::InlineThreadRenameInput {
                            app_state: app_state.clone(),
                            seed,
                            generation,
                            element_key: format!("wb-rename-input-{prefix}-{}", thread.id).into(),
                            palette: *palette,
                            locale,
                        }
                        .into_any_element()
                    } else {
                        let raw_title = crate::domain::normalize_single_line_title(
                            thread.display_title(locale),
                            96,
                        );
                        let (is_scheduled_prefix, stripped) =
                            super::title_elide::split_schedule_prefix(&raw_title);
                        let title = disambiguated_title
                            .map(str::to_owned)
                            .unwrap_or_else(|| stripped.to_owned());
                        let title_el = optical_text_align(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.sm)
                                .line_height(gpui_kit::relative(1.22))
                                .font_weight(if is_active {
                                    gpui_kit::FontWeight::MEDIUM
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    palette.text_primary
                                } else if is_archived {
                                    palette.text_muted
                                } else {
                                    palette.text_secondary
                                })
                                .whitespace_nowrap()
                                .truncate(),
                            &title,
                            palette.fonts.sm,
                            palette,
                        )
                        .child(title);
                        if is_room_thread || is_scheduled_prefix {
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .when(is_scheduled_prefix, |row| {
                                    row.child(
                                        Icon::new(LucideIcon::CalendarClock)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted.opacity(0.75))
                                            .flex_shrink_0(),
                                    )
                                })
                                .child(title_el)
                                .when(is_room_thread, |row| {
                                    row.child(
                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("wb-room-count-{prefix}-{}", thread.id).into(),
                                            ))
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(2.0))
                                            .child(
                                                Icon::new(LucideIcon::Users)
                                                    .size(palette.icon(10.0))
                                                    .text_color(palette.text_muted.opacity(0.8)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_muted.opacity(0.8))
                                                    .child(room_member_count.to_string()),
                                            )
                                            .test_support(),
                                    )
                                })
                                .into_any_element()
                        } else {
                            title_el.w_full().into_any_element()
                        }
                    }
                })
                .when(show_project_subtitle, |col| {
                    col.child(
                        div()
                            .w_full()
                            .text_size(palette.fonts.micro)
                            .line_height(gpui_kit::relative(1.22))
                            .text_color(palette.text_muted.opacity(0.8))
                            .whitespace_nowrap()
                            .truncate()
                            .child(proj_name),
                    )
                }),
        )
        .when(is_multi_selected, |row| {
            row.child(
                div()
                    .id(ElementId::Name(format!("wb-multi-selected-{prefix}-{}", thread.id).into()))
                    .w(px(24.0))
                    .h(px(24.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr_1()
                    .child(Icon::new(LucideIcon::Check).size(palette.icon(15.0)).text_color(palette.accent))
                    .test_support(),
            )
        })
        .when(!is_multi_selected, |row| {
            row.child(right_slot)
                .when_some(idle_hover_overlay, gpui_kit::ParentElement::child)
        })
        .test_support()
        .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            let targets = st_ctx.update(cx, |state, cx| {
                let targets = state.store.sidebar_selection.context_targets(&rows_for_context.order(), &tid_ctx);
                cx.notify();
                targets
            });
            if targets.len() > 1 {
                let menu = build_batch_thread_menu(&st_ctx, targets, locale, pal_more, cx);
                open_context_menu(&st_ctx, ev.position, menu, window, cx);
                return;
            }
            let menu = build_thread_context_menu(
                &st_ctx,
                tid_ctx.clone(),
                prefix_for_ctx.clone(),
                is_working,
                is_pinned,
                is_archived,
                has_completed_turns,
                session_mod_overrides,
                timeline_scroll_y,
                locale,
                pal_more,
                cx,
            );
            open_context_menu(&st_ctx, ev.position, menu, window, cx);
        })
}
