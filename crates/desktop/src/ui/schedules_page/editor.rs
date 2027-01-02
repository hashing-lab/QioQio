//! Editable instructions and conversation settings, alongside a live timing preview.
use super::*;

pub(super) struct Fields<'a> {
    pub nl: &'a Entity<InputState>,
    pub title: &'a Entity<InputState>,
    pub trigger: &'a Entity<InputState>,
    pub prompt: &'a Entity<TextareaState>,
    pub limit: &'a Entity<InputState>,
}

fn label(text: &'static str, p: &DesktopPalette) -> gpui_kit::Div {
    div()
        .text_size(p.fonts.sm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_primary)
        .child(text)
}

fn option(id: &'static str, label: &'static str) -> SegmentedOption {
    SegmentedOption {
        id: id.into(),
        label: label.into(),
        icon: None,
    }
}

pub(super) fn render(
    app: &Entity<AppState>,
    fields: Fields<'_>,
    p: &DesktopPalette,
    wide: bool,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let draft = &store.schedule_draft;
    let editing = draft.editing_id.is_some();
    let back = app.clone();
    let cancel = app.clone();
    let save = app.clone();
    let title = fields.title.clone();
    let prompt = fields.prompt.clone();
    let trigger = fields.trigger.clone();
    let limit = fields.limit.clone();
    let back_label = if store.schedule_editor_return_to_workspace {
        tr(l, "Back to chat", "返回对话")
    } else {
        tr(l, "Back to schedules", "返回任务列表")
    };
    let details = v_flex()
        .min_w_0()
        .gap_4()
        .when(wide, gpui_kit::Styled::flex_1)
        .when(!wide, gpui_kit::Styled::w_full)
        .child(
            v_flex()
                .gap_2()
                .child(label(tr(l, "Task name (optional)", "任务名称（可选）"), p))
                .child(Input::new(fields.title).cleanable(true)),
        )
        .child(
            v_flex()
                .gap_2()
                .child(label(tr(l, "Instructions", "任务内容"), p))
                .child(crate::ui::context_menu::with_textarea_edit_context_menu(
                    Textarea::new(fields.prompt),
                    fields.prompt,
                    app,
                )),
        )
        .child(conversation(app, p, cx))
        .child(advanced(app, &fields, p, cx));
    let timing = timing(app, &fields, p, cx);
    let content = if wide {
        h_flex()
            .w_full()
            .items_start()
            .gap_6()
            .child(details)
            .child(div().w(px(330.)).flex_shrink_0().child(timing))
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .gap_4()
            .child(details)
            .child(timing)
            .into_any_element()
    };
    v_flex()
        .id("schedule-editor")
        .w_full()
        .max_w(px(1000.))
        .h_full()
        .min_h_0()
        .gap_4()
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    icon_button(
                        "schedules-up",
                        LucideIcon::ArrowLeft,
                        ControlSize::Default,
                        p,
                    )
                    .tooltip(back_label)
                    .accessibility_label(back_label)
                    .on_click(move |_, _, cx| {
                        back.update(cx, |s, cx| {
                            s.store.close_schedule_editor();
                            cx.notify();
                        })
                    }),
                )
                .child(
                    div()
                        .text_size(p.fonts.lg)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(if editing {
                            tr(l, "Edit schedule", "编辑定时任务")
                        } else {
                            tr(l, "New schedule", "新建定时任务")
                        }),
                )
                .child({
                    let st_en = app.clone();
                    let enabled = draft.enabled;
                    let en_label = if enabled {
                        tr(l, "Enabled", "已启用")
                    } else {
                        tr(l, "Paused", "已暂停")
                    };
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Switch::new("sched-editor-enabled-switch")
                                .checked(enabled)
                                .accessibility_label(en_label)
                                .on_change(move |checked, _, cx| {
                                    st_en.update(cx, |s, cx| {
                                        s.store.schedule_draft.enabled = *checked;
                                        s.store.schedule_draft.error = None;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            div()
                                .text_size(p.fonts.xs)
                                .text_color(if enabled {
                                    p.text_secondary
                                } else {
                                    p.text_muted
                                })
                                .child(en_label),
                        )
                })
                .child(div().flex_1())
                .child(owner(app, store, p)),
        )
        .child(
            div()
                .id("sched-fields-scroll")
                .w_full()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("sched-fields-inner")
                        .size_full()
                        .overflow_y_scrollbar()
                        .p_1()
                        .child(content),
                )
                .test_support(),
        )
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(p.fonts.xs)
                        .text_color(p.danger)
                        .when_some(draft.error.clone(), gpui_kit::ParentElement::child),
                )
                .child(
                    action_button(
                        "sched-cancel-edit",
                        tr(l, "Cancel", "取消"),
                        ControlTone::Ghost,
                        ControlSize::Default,
                        p,
                    )
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, |s, cx| {
                            s.store.close_schedule_editor();
                            cx.notify();
                        })
                    }),
                )
                .child(
                    action_button(
                        "sched-save-btn",
                        if editing {
                            tr(l, "Save changes", "保存修改")
                        } else {
                            tr(l, "Create schedule", "创建任务")
                        },
                        ControlTone::Primary,
                        ControlSize::Default,
                        p,
                    )
                    .disabled(draft.nl_in_flight)
                    .on_click(move |_, _, cx| {
                        let t = title.read(cx).value().to_string();
                        let expr = trigger.read(cx).value().to_string();
                        let instructions = prompt.read(cx).value().to_string();
                        let count = limit.read(cx).value().to_string();
                        save.update(cx, |s, cx| {
                            s.submit_schedule_draft_live(t, expr, instructions, count, cx)
                        });
                    }),
                ),
        )
        .test_support()
        .into_any_element()
}

fn conversation(app: &Entity<AppState>, p: &DesktopPalette, cx: &App) -> AnyElement {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let d = &store.schedule_draft;
    let scope = app.clone();
    let picker = app.clone();
    let selected = d.target_thread_id.clone();
    let scope_project_id = d
        .editing_id
        .as_deref()
        .and_then(|eid| store.scheduled_tasks.iter().find(|t| t.id == eid))
        .and_then(|t| (!t.project_id.is_empty()).then_some(t.project_id.as_str()))
        .or_else(|| store.active_project().map(|p| p.id.as_str()));
    let mut options: Vec<_> = store
        .eligible_schedule_target_threads(scope_project_id)
        .into_iter()
        .map(|t| (t.id.clone(), t.display_title(l).to_string()))
        .collect();
    if let Some(ref sel_id) = selected
        && !options.iter().any(|(id, _)| id == sel_id)
        && let Some(bound) = store
            .threads
            .iter()
            .find(|t| t.id == *sel_id && !t.archived && !t.is_multi_agent_room())
    {
        options.insert(0, (bound.id.clone(), bound.display_title(l).to_string()));
    }
    let empty = options.is_empty();
    let first = options.first().map(|(id, _)| id.clone());
    let (index, help) = match d.scope {
        ScheduleScope::DedicatedThread => (
            0,
            tr(
                l,
                "Reuse a dedicated chat for this task.",
                "为任务保留一个专属对话，后续运行沿用上下文。",
            ),
        ),
        ScheduleScope::ExistingThread => (
            1,
            tr(
                l,
                "Choose a single-agent chat in this project.",
                "选择当前项目中的单人对话。",
            ),
        ),
        ScheduleScope::NewThreadEachRun => (
            2,
            tr(
                l,
                "Each run starts with a fresh conversation.",
                "每次运行都从空白对话开始。",
            ),
        ),
    };
    let target = store
        .threads
        .iter()
        .find(|t| Some(&t.id) == selected.as_ref() && !t.archived && !t.is_multi_agent_room())
        .map(|t| t.display_title(l).to_owned())
        .unwrap_or_else(|| tr(l, "Choose a conversation", "选择对话").to_owned());
    v_flex()
        .id("sched-session-strategy")
        .gap_2()
        .items_start()
        .child(label(tr(l, "Conversation", "对话"), p))
        .child(segmented_control(
            "sched-scope-seg",
            vec![
                option("sched-scope-dedicated", tr(l, "Dedicated", "专属对话")),
                option("sched-scope-thread", tr(l, "Existing", "已有对话")),
                option("sched-scope-proj", tr(l, "New each run", "每次新建")),
            ],
            index,
            ControlSize::Compact,
            p,
            move |index, _, cx| {
                scope.update(cx, |s, cx| {
                    let d = &mut s.store.schedule_draft;
                    d.scope = match index {
                        0 => ScheduleScope::DedicatedThread,
                        1 => ScheduleScope::ExistingThread,
                        _ => ScheduleScope::NewThreadEachRun,
                    };
                    if d.scope == ScheduleScope::ExistingThread && d.target_thread_id.is_none() {
                        d.target_thread_id = first.clone()
                    }
                    d.error = None;
                    cx.notify();
                })
            },
        ))
        .when(index == 1, |col| {
            col.child(
                action_button(
                    "sched-target-thread-picker",
                    target,
                    ControlTone::Secondary,
                    ControlSize::Default,
                    p,
                )
                .max_w_full()
                .icon(Icon::new(LucideIcon::ChevronDown))
                .disabled(options.is_empty())
                .on_click(move |event, window, cx| {
                    let mut menu = ContextMenuBuilder::new("sched-target-threads");
                    for (id, title) in &options {
                        let state = picker.clone();
                        let tid = id.clone();
                        menu = menu.item(
                            format!("sched-target-{id}"),
                            title.clone(),
                            (selected.as_ref() == Some(id)).then_some(LucideIcon::Check),
                            move |_, cx| {
                                state.update(cx, |s, cx| {
                                    s.store.schedule_draft.target_thread_id = Some(tid.clone());
                                    s.store.schedule_draft.error = None;
                                    cx.notify();
                                })
                            },
                        );
                    }
                    open_context_menu(&picker, event.position(), menu, window, cx);
                }),
            )
        })
        .child(
            div()
                .text_size(p.fonts.xs)
                .text_color(p.text_secondary)
                .child(if index == 1 && empty {
                    tr(
                        l,
                        "No eligible conversations in this project.",
                        "当前项目没有可用的单人对话。",
                    )
                } else {
                    help
                }),
        )
        .test_support()
        .into_any_element()
}

fn timing(app: &Entity<AppState>, fields: &Fields<'_>, p: &DesktopPalette, cx: &App) -> AnyElement {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let d = &store.schedule_draft;
    let input = fields.trigger;
    let expr = input.read(cx).value().to_string();
    let completed = d
        .editing_id
        .as_ref()
        .and_then(|id| store.scheduled_tasks.iter().find(|t| t.id == *id))
        .map_or(0, |t| t.run_count);
    let raw_limit = fields.limit.read(cx).value().trim().to_owned();
    let parsed_limit: Result<Option<u64>, &'static str> = if raw_limit.is_empty() {
        Ok(None)
    } else {
        match raw_limit.parse::<u64>() {
            Ok(0) => Err(tr(
                l,
                "Run limit must be at least 1.",
                "运行次数上限至少为 1。",
            )),
            Ok(n) => Ok(Some(n)),
            Err(_) => Err(tr(
                l,
                "Run limit must be a positive integer.",
                "运行次数上限须为正整数。",
            )),
        }
    };
    let limit_reached = matches!(parsed_limit, Ok(Some(limit)) if limit <= completed);
    let remaining = match parsed_limit {
        Ok(Some(limit)) => limit.saturating_sub(completed).min(3) as usize,
        _ => 3,
    };
    let now = Utc::now().timestamp_millis();
    let tz = local_tz_offset_secs();
    let preview = DesktopStore::parse_draft_trigger_with_enabled(
        d.trigger_kind,
        &expr,
        now,
        tz,
        d.enabled,
    )
    .map(|t| preview_next_runs(&t, now, tz, remaining));
    let (index, hint, presets): (usize, _, &[(&'static str, &'static str)]) = match d.trigger_kind {
        ScheduleTriggerKind::Once => (
            0,
            tr(
                l,
                "Delay or local time (YYYY-MM-DD HH:MM)",
                "延迟时长或本地时间（YYYY-MM-DD HH:MM）",
            ),
            &[
                ("5m", tr(l, "In 5 min", "5 分钟后")),
                ("15m", tr(l, "In 15 min", "15 分钟后")),
                ("1h", tr(l, "In 1 hour", "1 小时后")),
                ("2h", tr(l, "In 2 hours", "2 小时后")),
            ],
        ),
        ScheduleTriggerKind::Interval => (
            1,
            tr(l, "Minimum interval is 60 seconds.", "最短间隔为 60 秒。"),
            &[
                ("10m", tr(l, "10 min", "10 分钟")),
                ("30m", tr(l, "30 min", "30 分钟")),
                ("1h", tr(l, "1 hour", "1 小时")),
                ("6h", tr(l, "6 hours", "6 小时")),
            ],
        ),
        ScheduleTriggerKind::Cron => (
            2,
            tr(
                l,
                "For a named time zone, prefix the expression with CRON_TZ=Asia/Shanghai.",
                "可在表达式前加 CRON_TZ=Asia/Shanghai 指定时区。",
            ),
            &[
                ("@daily", tr(l, "Midnight", "每天零点")),
                ("0 9 * * MON-FRI", tr(l, "Weekdays 9 am", "工作日 9 点")),
                ("0 */2 * * *", tr(l, "Every 2 hours", "每 2 小时")),
            ],
        ),
    };
    let kind = app.clone();
    let trigger = input.clone();
    v_flex()
        .id("sched-timing")
        .w_full()
        .rounded_lg()
        .p_4()
        .gap_3()
        .bg(p.bg_sidebar)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(LucideIcon::Clock)
                        .size(p.controls.icon_md)
                        .text_color(p.text_secondary),
                )
                .child(label(tr(l, "Schedule", "运行时间"), p)),
        )
        .child(h_flex().child(segmented_control(
            "sched-kind-seg",
            vec![
                option("sched-kind-once", tr(l, "Once", "单次")),
                option("sched-kind-interval", tr(l, "Interval", "间隔")),
                option("sched-kind-cron", "Cron"),
            ],
            index,
            ControlSize::Compact,
            p,
            move |i, window, cx| {
                let (next, value) = match i {
                    0 => (ScheduleTriggerKind::Once, "15m"),
                    2 => (ScheduleTriggerKind::Cron, "0 9 * * MON-FRI"),
                    _ => (ScheduleTriggerKind::Interval, "30m"),
                };
                if kind.read(cx).store.schedule_draft.trigger_kind == next {
                    return;
                }
                kind.update(cx, |s, cx| {
                    s.store.schedule_draft.trigger_kind = next;
                    s.store.schedule_draft.error = None;
                    cx.notify();
                });
                trigger.update(cx, |field, cx| field.set_value(value, window, cx));
            },
        )))
        .child(Input::new(input))
        .child(
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(presets.iter().map(|&(value, caption)| {
                    let field = input.clone();
                    action_button(
                        format!("sched-preset-{value}"),
                        caption.to_owned(),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        p,
                    )
                    .selected(expr.trim() == value)
                    .on_click(move |_, window, cx| {
                        field.update(cx, |i, cx| i.set_value(value, window, cx))
                    })
                })),
        )
        .child(
            div()
                .text_size(p.fonts.xs)
                .text_color(p.text_secondary)
                .child(hint),
        )
        .child(
            v_flex()
                .id("sched-preview")
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(p.border)
                .child(label(
                    if d.enabled {
                        tr(l, "Upcoming runs", "预计执行时间")
                    } else {
                        tr(l, "If resumed", "恢复后预计执行时间")
                    },
                    p,
                ))
                .child(match preview {
                    Ok(runs) if !runs.is_empty() => v_flex()
                        .gap_2()
                        .children(runs.iter().enumerate().map(|(idx, ms)| {
                            h_flex()
                                .id(ElementId::Name(format!("sched-preview-{idx}").into()))
                                .test_support()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(p.fonts.sm)
                                        .text_color(if idx == 0 {
                                            p.accent
                                        } else {
                                            p.text_secondary
                                        })
                                        .child(format_local_timestamp(*ms, now, tz)),
                                )
                                .child(
                                    div()
                                        .text_size(p.fonts.xs)
                                        .text_color(p.text_muted)
                                        .child(format_countdown_label(now, *ms, l)),
                                )
                        }))
                        .into_any_element(),
                    Ok(_) if limit_reached => div()
                        .text_size(p.fonts.xs)
                        .text_color(p.warning)
                        .child(tr(l, "Run limit reached", "已达运行次数上限"))
                        .into_any_element(),
                    Ok(_) => div()
                        .text_size(p.fonts.xs)
                        .text_color(p.text_secondary)
                        .child(tr(l, "No upcoming run", "暂无安排"))
                        .into_any_element(),
                    Err(err) => div()
                        .text_size(p.fonts.xs)
                        .text_color(p.danger)
                        .child(err)
                        .into_any_element(),
                })
                .test_support(),
        )
        .test_support()
        .into_any_element()
}
fn advanced(
    app: &Entity<AppState>,
    fields: &Fields<'_>,
    p: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let l = store.active_locale();
    let d = &store.schedule_draft;
    let expanded = store.schedule_advanced_open;
    let toggle = app.clone();
    let parse = app.clone();
    let mode = app.clone();
    let input = fields.nl.clone();
    let modes = [
        WorkMode::Act,
        WorkMode::Plan,
        WorkMode::Auto,
        WorkMode::FullAccess,
    ];
    let ids = [
        "sched-mode-act",
        "sched-mode-plan",
        "sched-mode-auto",
        "sched-mode-full-access",
    ];
    let idx = modes
        .iter()
        .position(|m| *m == d.work_mode)
        .unwrap_or_default();
    let mut summary = work_mode_label(d.work_mode, l).to_owned();
    if let Ok(n) = fields.limit.read(cx).value().trim().parse::<u64>()
        && n > 0
    {
        summary.push_str(&match l {
            Locale::ZhCn => format!(" · 最多 {n} 次"),
            Locale::EnUs => format!(" · Max {n}"),
        });
    }
    v_flex()
        .w_full()
        .gap_3()
        .pt_3()
        .border_t_1()
        .border_color(p.border_subtle)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    action_button(
                        "sched-advanced",
                        tr(l, "Advanced · AI fill", "高级选项 · AI 填写"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        p,
                    )
                    .icon(Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    }))
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, |s, cx| {
                            s.store.schedule_advanced_open = !expanded;
                            cx.notify();
                        })
                    }),
                )
                .when(!expanded, |r| {
                    r.child(
                        div()
                            .id("sched-options-summary")
                            .text_size(p.fonts.xs)
                            .text_color(p.text_secondary)
                            .child(summary)
                            .test_support(),
                    )
                }),
        )
        .when(expanded || d.nl_in_flight || d.nl_error.is_some(), |col| {
            col.child(
                v_flex()
                    .id("sched-nl-bar")
                    .w_full()
                    .gap_2()
                    .child(label(
                        tr(l, "Describe the schedule", "用一句话描述任务和时间"),
                        p,
                    ))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(fields.nl).cleanable(true)),
                            )
                            .child(
                                action_button(
                                    "sched-nl-parse-btn",
                                    if d.nl_in_flight {
                                        tr(l, "Cancel", "取消")
                                    } else {
                                        tr(l, "AI fill", "AI 填写")
                                    },
                                    ControlTone::Secondary,
                                    ControlSize::Default,
                                    p,
                                )
                                .icon(Icon::new(if d.nl_in_flight {
                                    LucideIcon::X
                                } else {
                                    LucideIcon::Sparkles
                                }))
                                .on_click(move |_, _, cx| {
                                    let is_in_flight =
                                        parse.read(cx).store.schedule_draft.nl_in_flight;
                                    if is_in_flight {
                                        parse.update(cx, |s, cx| {
                                            s.store.schedule_draft.nl_generation =
                                                s.store.schedule_draft.nl_generation.wrapping_add(1);
                                            s.store.schedule_draft.nl_in_flight = false;
                                            cx.notify();
                                        });
                                    } else {
                                        let text = input.read(cx).value().to_string();
                                        parse.update(cx, |s, cx| {
                                            s.parse_schedule_nl_draft_live(text, cx)
                                        });
                                    }
                                }),
                            ),
                    )
                    .when_some(d.nl_error.clone(), |row, err| {
                        row.child(
                            div()
                                .id("sched-nl-error")
                                .text_size(p.fonts.xs)
                                .text_color(p.danger)
                                .child(err)
                                .test_support(),
                        )
                    })
                    .test_support(),
            )
        })
        .when(expanded, |col| {
            col.child(
                v_flex()
                    .id("sched-advanced-fields")
                    .gap_2()
                    .items_start()
                    .child(label(tr(l, "Execution mode", "执行模式"), p))
                    .child(segmented_control(
                        "sched-mode-seg",
                        modes
                            .iter()
                            .zip(ids)
                            .map(|(m, id)| option(id, work_mode_label(*m, l)))
                            .collect(),
                        idx,
                        ControlSize::Compact,
                        p,
                        move |idx, _, cx| {
                            mode.update(cx, |s, cx| {
                                s.store.schedule_draft.work_mode = modes[idx];
                                cx.notify();
                            })
                        },
                    ))
                    .child({
                        let raw_lim = fields.limit.read(cx).value().trim().to_owned();
                        let lim_err = if raw_lim.is_empty() {
                            None
                        } else {
                            match raw_lim.parse::<u64>() {
                                Ok(0) => Some(tr(
                                    l,
                                    "Run limit must be at least 1",
                                    "运行次数上限至少为 1",
                                )),
                                Ok(_) => None,
                                Err(_) => Some(tr(
                                    l,
                                    "Enter a positive integer",
                                    "请输入正整数",
                                )),
                            }
                        };
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_3()
                                    .items_center()
                                    .child(label(tr(l, "Run limit", "次数上限"), p))
                                    .child(div().w(px(148.)).child(Input::new(fields.limit))),
                            )
                            .when_some(lim_err, |col, msg| {
                                col.child(
                                    div()
                                        .id("sched-limit-error")
                                        .text_size(p.fonts.xs)
                                        .text_color(p.danger)
                                        .child(msg)
                                        .test_support(),
                                )
                            })
                    })
                    .child(
                        div()
                            .text_size(p.fonts.xs)
                            .text_color(p.text_secondary)
                            .child(tr(
                                l,
                                "Runs more than five minutes late are skipped.",
                                "错过超过 5 分钟的执行会被跳过。",
                            )),
                    )
                    .test_support(),
            )
        })
        .into_any_element()
}
