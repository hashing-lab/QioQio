//! Right Dock Member Inspector rendered inside `RightDockTab::ChildConversation` when a user
//! inspects a Room participant from the Member Strip.
//!
//! Displays live member state, backend/model, recent tool log entries, associated task worktrees,
//! Cancel / Reset / Edit actions, and an independent Steer box sending `RoomSteer` to that member.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ElementId, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};

use crate::domain::{
    ParticipantTag, RoomMemberState, RoomTaskWorktree, ToastLevel, ToolStatus, WorkLogEntry,
    participant_accent_slot,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::composer::clean_model_display_label;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, empty_state, inline_label, send_button, status_label,
    style_surface_card,
};

use super::accents::{member_state_dot_color, member_state_label, render_participant_badge};

struct SteerComposerState {
    input: Entity<TextareaState>,
    synced_target: Option<(String, String)>,
    scroll: ScrollHandle,
    _sub: Subscription,
}

fn dispatch_member_message_or_steer(
    app_state: &Entity<AppState>,
    input: &Entity<TextareaState>,
    thread_id: &str,
    member_id: &str,
    member_handle: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let raw = input.read(cx).value().trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let is_busy = app_state
        .read(cx)
        .store
        .room_member_view(thread_id, member_id)
        .is_some_and(crate::domain::MemberRuntimeView::is_active_work);
    if !is_busy {
        app_state.update(cx, |s, cx| {
            s.store.set_room_member_steer_draft(thread_id, member_id, String::new());
            s.submit_room_message(format!("@{member_handle} {raw}"), cx);
        });
        input.update(cx, |inp, cx| inp.set_value("", window, cx));
        return;
    }
    let sent = app_state.update(cx, |s, cx| {
        let ok = s
            .store
            .submit_room_member_steer(thread_id, member_id, Some(&raw));
        let loc = s.store.active_locale();
        if ok {
            s.store.push_toast(
                ToastLevel::Info,
                match loc {
                    Locale::EnUs => format!("Steered @{member_handle}"),
                    Locale::ZhCn => format!("已向 @{member_handle} 发送插话纠偏"),
                },
                None,
            );
        } else {
            s.store.push_toast(
                ToastLevel::Warning,
                tr(
                    loc,
                    "Member has no active live room session yet",
                    "该成员暂无运行中的房间会话",
                ),
                Some(
                    tr(
                        loc,
                        "Send a message in the main composer first to start the room session.",
                        "请先在主输入框发送消息以启动多智能体房间会话。",
                    )
                    .to_owned(),
                ),
            );
        }
        cx.notify();
        ok
    });
    if sent {
        input.update(cx, |inp, cx| inp.set_value("", window, cx));
    }
}

fn localize_builtin_role_prompt(raw: &str, locale: Locale) -> String {
    if locale != Locale::ZhCn {
        return raw.to_owned();
    }
    match raw.trim() {
        "Coordinate task decomposition, delegate implementation and review steps, and synthesize final decisions."
        | "Coordinate work, break down tasks clearly, and synthesize final results." => {
            "统筹任务拆解，分派实现与审阅任务，并汇总最终结论。".to_owned()
        }
        "Implement focused changes, run targeted checks, and report concrete verification results."
        | "Implement focused changes cleanly and run targeted verification." => {
            "聚焦代码实现，执行针对性验证并回报具体结果。".to_owned()
        }
        "Perform independent read-only code review for correctness, edge cases, and maintainability."
        | "Review changes read-only for correctness, regressions, and clarity."
        | "Independently verify changes in read-only mode, checking correctness, regressions, and clarity."
        | "Review changes read-only and report concrete findings." => {
            "在只读模式下独立审查变更，检查正确性、回归风险与清晰度。".to_owned()
        }
        "Design and implement requested changes cleanly with targeted verification."
        | "Build and verify the requested changes cleanly." => {
            "设计并实现目标改动，完成针对性验证。".to_owned()
        }
        _ => raw.to_owned(),
    }
}

fn render_tool_log_row(entry: &WorkLogEntry, palette: &DesktopPalette, locale: Locale) -> AnyElement {
    let (icon, color) = match entry.status {
        ToolStatus::Running => (LucideIcon::Activity, palette.status_running),
        ToolStatus::Success => (LucideIcon::CircleCheck, palette.success),
        ToolStatus::Failed => (LucideIcon::CircleAlert, palette.danger),
        ToolStatus::Cancelled => (LucideIcon::Square, palette.text_muted),
        ToolStatus::Unconfirmed => (LucideIcon::Clock, palette.warning),
    };
    let duration_badge = (entry.duration_ms > 0).then(|| {
        if entry.duration_ms >= 1000 {
            format!("{:.1}s", entry.duration_ms as f64 / 1000.0)
        } else {
            format!("{}ms", entry.duration_ms)
        }
    });

    v_flex()
        .id(ElementId::Name(format!("room-insp-tool-{}", entry.id).into()))
        .w_full()
        .min_w_0()
        .p_2p5()
        .gap_1()
        .map(|s| style_surface_card(s, palette))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(Icon::new(icon).size(palette.controls.icon_sm).text_color(color))
                        .child(
                            inline_label(entry.title.clone(), palette.fonts.xs, palette)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .truncate(),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when_some(duration_badge, |row, dur| {
                            row.child(
                                div()
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(dur),
                            )
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(color)
                                .child(entry.status.label_for(locale)),
                        ),
                ),
        )
        .when(!entry.target.trim().is_empty(), |card| {
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .truncate()
                    .child(entry.target.clone()),
            )
        })
        .when(!entry.summary.trim().is_empty(), |card| {
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(entry.summary.clone()),
            )
        })
        .test_support()
        .into_any_element()
}

/// Renders the Right Dock Room Member Inspector when `store.active_room_inspector()` is `Some`.
pub fn render_room_member_inspector(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let (
        thread_id,
        member,
        tag,
        state,
        active_tool,
        draft_steer,
        recent_tools,
        member_worktrees,
        storage_blocked,
        locale,
    ) = {
        let store = &app_state.read(cx).store;
        let (tid, member, runtime) = store.active_room_inspector()?;
        let thread = store.threads.iter().find(|t| t.id == tid)?;
        let cfg = thread.room_config.as_ref()?;
        let idx = cfg.participant_index(&member.id).unwrap_or(0);
        let tag = ParticipantTag {
            member_id: member.id.clone(),
            handle: member.handle.clone(),
            display_name: member.display_name.clone(),
            accent_slot: participant_accent_slot(idx),
        };
        let (state, active_tool, draft_steer, recent_tools) = match runtime {
            Some(v) => (
                v.state,
                v.active_tool.clone(),
                v.draft_steer.clone(),
                v.recent_tools.clone(),
            ),
            None => (RoomMemberState::Idle, None, String::new(), Vec::new()),
        };
        let worktrees: Vec<RoomTaskWorktree> = cfg
            .task_worktrees
            .iter()
            .filter(|wt| {
                wt.member_id.as_deref() == Some(member.id.as_str())
                    || wt
                        .member_handle
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case(&member.handle))
            })
            .cloned()
            .collect();
        (
            tid.to_owned(),
            member.clone(),
            tag,
            state,
            active_tool,
            draft_steer,
            recent_tools,
            worktrees,
            store.workspace_storage_error.is_some(),
            store.active_locale(),
        )
    };

    let app_for_sub = app_state.clone();
    let steer_state = window.use_keyed_state("room-insp-steer-state", cx, move |window, cx| {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(true)
                .auto_grow(1, 5)
                .placeholder("Steer this member...")
        });
        let st_ev = app_for_sub.clone();
        let sub = cx.subscribe_in(&input, window, move |_, inp, ev: &InputEvent, window, cx| {
            let target = st_ev.read(cx).store.selected_room_inspector.clone();
            let Some((tid, mid)) = target else {
                return;
            };
            match ev {
                InputEvent::Change => {
                    let val = inp.read(cx).value().to_string();
                    st_ev.update(cx, |s, cx| {
                        s.store.set_room_member_steer_draft(&tid, &mid, val);
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { shift: false, .. } => {
                    let handle = st_ev
                        .read(cx)
                        .store
                        .active_room_inspector()
                        .map(|(_, m, _)| m.handle.clone())
                        .unwrap_or_else(|| mid.clone());
                    dispatch_member_message_or_steer(
                        &st_ev, inp, &tid, &mid, &handle, window, cx,
                    );
                }
                _ => {}
            }
        });
        SteerComposerState {
            input,
            synced_target: None,
            scroll: ScrollHandle::new(),
            _sub: sub,
        }
    });

    let is_active_work = matches!(
        state,
        RoomMemberState::Thinking | RoomMemberState::Streaming | RoomMemberState::RunningTools
    );
    let target_key = (thread_id.clone(), member.id.clone());
    let (steer_input, tools_scroll, needs_sync) = {
        let r = steer_state.read(cx);
        (
            r.input.clone(),
            r.scroll.clone(),
            r.synced_target.as_ref() != Some(&target_key),
        )
    };
    let placeholder_text = match (locale, is_active_work) {
        (Locale::EnUs, true) => format!("Steer @{} mid-flight…", member.handle),
        (Locale::ZhCn, true) => format!("向 @{} 发送中途纠偏…", member.handle),
        (Locale::EnUs, false) => format!("Message @{} directly…", member.handle),
        (Locale::ZhCn, false) => format!("直接向 @{} 发消息…", member.handle),
    };
    if needs_sync {
        steer_input.update(cx, |inp, cx| {
            inp.set_placeholder(placeholder_text.clone(), window, cx);
            inp.set_value(draft_steer.clone(), window, cx);
        });
        steer_state.update(cx, |st, _| st.synced_target = Some(target_key));
    } else {
        steer_input.update(cx, |inp, cx| {
            inp.set_placeholder(placeholder_text.clone(), window, cx);
            if draft_steer.is_empty() && !inp.value().is_empty() {
                inp.set_value("", window, cx);
            }
        });
    }

    let model_text = member
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|m| clean_model_display_label("", m))
        .unwrap_or_else(|| tr(locale, "Thread / Agent default", "默认模型").to_owned());
    let status_dot = member_state_dot_color(state, palette);
    let status_text = match active_tool.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(tool) => format!("{} · {tool}", member_state_label(state, locale)),
        None => member_state_label(state, locale).to_owned(),
    };
    let focused = steer_input.read(cx).focus_handle(cx).is_focused(window);
    let steer_val = steer_input.read(cx).value().to_string();
    let can_send_steer = !storage_blocked && !steer_val.trim().is_empty();

    let st_cancel = app_state.clone();
    let tid_cancel = thread_id.clone();
    let mid_cancel = member.id.clone();

    let st_reset = app_state.clone();
    let tid_reset = thread_id.clone();
    let mid_reset = member.id.clone();

    let st_edit = app_state.clone();
    let tid_edit = thread_id.clone();
    let mid_edit = member.id.clone();

    let st_send = app_state.clone();
    let inp_send = steer_input.clone();
    let tid_send = thread_id.clone();
    let mid_send = member.id.clone();
    let handle_send = member.handle.clone();
    let steer_send_tip = if is_active_work {
        tr(locale, "Send mid-flight steer to this member", "向运行中的成员发送纠偏指令")
    } else {
        tr(locale, "Send direct message to this member", "直接向该成员发送消息")
    };

    let panel = v_flex()
        .id("room-member-inspector")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .size_full()
        .overflow_hidden()
        .bg(palette.bg_canvas)
        // Header
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .min_w_0()
                .px_4()
                .pt_3p5()
                .pb_3()
                .gap_2()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(render_agent_runtime_icon(
                                    member.backend,
                                    palette.icon(15.0),
                                    palette,
                                ))
                                .child(render_participant_badge(
                                    &tag,
                                    "room-insp-handle-badge",
                                    true,
                                    palette,
                                ))
                                .when(member.is_lead, |row| {
                                    row.child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded(palette.controls.radius_sm)
                                            .bg(palette.warning_soft)
                                            .child(
                                                Icon::new(LucideIcon::Crown)
                                                    .size(palette.icon(10.5))
                                                    .text_color(palette.warning),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.warning)
                                                    .child("Lead"),
                                            ),
                                    )
                                })
                                .when(member.effective_read_only(), |row| {
                                    row.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded(palette.controls.radius_sm)
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(tr(locale, "Read-only", "只读")),
                                    )
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            status_label(status_text, palette.text_secondary, status_dot, palette)
                                .id("room-insp-status")
                                .test_support(),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(format!("{} · {model_text}", member.backend.display_name())),
                        ),
                )
                .when_some(
                    member
                        .role_prompt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    |hdr, role| {
                        hdr.child(
                            div()
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .rounded(palette.controls.radius_md)
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(localize_builtin_role_prompt(role, locale)),
                        )
                    },
                )
                .when(!member_worktrees.is_empty(), |hdr| {
                    hdr.child(h_flex().w_full().flex_wrap().gap_1p5().children(
                        member_worktrees.into_iter().map(|wt| {
                            let st_wt = app_state.clone();
                            let tid_wt = thread_id.clone();
                            let task_id = wt.task_id.clone();
                            let label = if wt.branch.trim().is_empty() {
                                wt.task_id.clone()
                            } else {
                                wt.branch.clone()
                            };
                            let tip = tr(
                                locale,
                                "Open task worktree diff",
                                "在 Diff 面板查看任务工作树变更",
                            );
                            h_flex()
                                .id(ElementId::Name(
                                    format!("room-insp-wt-{}", wt.task_id).into(),
                                ))
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .gap_1()
                                .items_center()
                                .rounded(palette.controls.radius_sm)
                                .bg(palette.accent_soft)
                                .border_1()
                                .border_color(palette.accent.opacity(0.32))
                                .hover(|s| s.border_color(palette.accent))
                                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                                .on_click(move |_, _, cx| {
                                    st_wt.update(cx, |s, cx| {
                                        s.select_task_worktree_diff(
                                            tid_wt.clone(),
                                            task_id.clone(),
                                            cx,
                                        );
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::GitBranch)
                                        .size(palette.icon(11.5))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    inline_label(label, palette.fonts.micro, palette)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent),
                                )
                                .test_support()
                        }),
                    ))
                })
                // Action bar: Cancel / Reset / Edit
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .child(
                            action_button(
                                "room-insp-cancel",
                                tr(locale, "Cancel", "中断"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Square))
                            .disabled(!is_active_work)
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.cancel_room_member(&tid_cancel, &mid_cancel);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "room-insp-reset",
                                tr(locale, "Reset", "重置"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::RotateCcw))
                            .on_click(move |_, _, cx| {
                                st_reset.update(cx, |s, cx| {
                                    s.store.reset_room_member(&tid_reset, &mid_reset);
                                    let loc = s.store.active_locale();
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(loc, "Member context reset", "成员上下文已重置"),
                                        None,
                                    );
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "room-insp-edit",
                                tr(locale, "Edit", "编辑"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Pencil))
                            .on_click(move |_, _, cx| {
                                st_edit.update(cx, |s, cx| {
                                    s.store.open_edit_room_member_modal(&tid_edit, &mid_edit);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Recent tool log list
        .child(
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_flex()
                        .id("room-insp-tools")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .track_scroll(&tools_scroll)
                        .px_4()
                        .py_3()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "RECENT ACTIVITY", "近期工具调用")),
                        )
                        .when(recent_tools.is_empty(), |col| {
                            col.child(empty_state(tr(
                                locale,
                                "No recent tool calls for this member yet.",
                                "该成员暂无近期工具调用记录。",
                            )))
                        })
                        .children(
                            recent_tools
                                .iter()
                                .rev()
                                .map(|entry| render_tool_log_row(entry, palette, locale)),
                        )
                        .test_support(),
                )
                .vertical_scrollbar(&tools_scroll),
        )
        // Independent Steer box
        .child(
            v_flex()
                .flex_shrink_0()
                .w_full()
                .px_4()
                .pt_2()
                .pb_3()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(
                    v_flex()
                        .id("room-insp-steer-box")
                        .w_full()
                        .min_w_0()
                        .p_2()
                        .gap_1p5()
                        .rounded_lg()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if focused {
                            palette.border_focus
                        } else {
                            palette.border_subtle
                        })
                        .child(
                            Textarea::new(&steer_input)
                                .appearance(false)
                                .bordered(false)
                                .readonly(storage_blocked),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(match (locale, is_active_work) {
                                            (Locale::EnUs, true) => {
                                                format!("Mid-flight steer → @{}", member.handle)
                                            }
                                            (Locale::ZhCn, true) => {
                                                format!("中途插话纠偏 → @{}", member.handle)
                                            }
                                            (Locale::EnUs, false) => {
                                                format!("Direct message → @{}", member.handle)
                                            }
                                            (Locale::ZhCn, false) => {
                                                format!("直接发消息 → @{}", member.handle)
                                            }
                                        }),
                                )
                                .child(
                                    send_button("room-insp-steer-send", LucideIcon::ArrowUp, palette)
                                        .accessibility_label(steer_send_tip)
                                        .tooltip(steer_send_tip)
                                        .disabled(!can_send_steer)
                                        .on_click(move |_, window, cx| {
                                            dispatch_member_message_or_steer(
                                                &st_send,
                                                &inp_send,
                                                &tid_send,
                                                &mid_send,
                                                &handle_send,
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        )
                        .test_support(),
                ),
        )
        .test_support();

    Some(panel.into_any_element())
}
