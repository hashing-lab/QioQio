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
    AnyElement, App, AppContext as _, ElementId, Entity, EntityInputHandler as _, Focusable as _,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};

use crate::domain::{
    MemberPrivateTurn, ParticipantTag, RoomMemberState, RoomTaskWorktree, ToastLevel,
    participant_accent_slot,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::composer::clean_model_display_label;
use crate::ui::controls::{
    ControlSize, icon_button, inline_label, send_button, status_label,
};
use crate::ui::messages_timeline::CHAT_MAX_WIDTH;

use super::accents::{member_state_dot_color, member_state_label, render_participant_badge};
use super::member_inspector_stream::{
    collect_public_member_turns, render_member_trace_children,
};

struct SteerComposerState {
    input: Entity<TextareaState>,
    synced_target: Option<(String, String)>,
    last_placeholder: String,
    last_item_count: usize,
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
        .is_some_and(|v| {
            v.is_active_work()
                || matches!(
                    v.state,
                    RoomMemberState::PendingApproval | RoomMemberState::WaitingUserInput
                )
        });
    if !is_busy {
        let sent = app_state.update(cx, |s, cx| {
            s.submit_room_private_message(
                thread_id.to_owned(),
                member_id.to_owned(),
                raw.clone(),
                cx,
            )
        });
        if sent {
            input.update(cx, |inp, cx| inp.set_value("", window, cx));
        }
        return;
    }
    let sent = app_state.update(cx, |s, cx| {
        let ok = s
            .store
            .submit_room_member_steer(thread_id, member_id, Some(&raw));
        let loc = s.store.active_locale();
        let _ = member_handle;
        if !ok {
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
        private_turns,
        public_turns,
        room_config,
        fallback_model_id,
        member_worktrees,
        active_workdir,
        expanded_wide,
        highlighter,
        storage_blocked,
        expanded_process_folds,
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
        let (state, active_tool, draft_steer, recent_tools, private_turns) = match runtime {
            Some(v) => (
                v.state,
                v.active_tool.clone(),
                v.draft_steer.clone(),
                v.recent_tools.clone(),
                v.private_turns.clone(),
            ),
            None => (
                RoomMemberState::Idle,
                None,
                String::new(),
                Vec::new(),
                Vec::<MemberPrivateTurn>::new(),
            ),
        };
        let timeline = store
            .timelines
            .get(tid)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let public_turns = collect_public_member_turns(timeline, &member.id, &member.handle);
        let fallback_model = member
            .model_id
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| thread.model_id.clone());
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
            private_turns,
            public_turns,
            cfg.clone(),
            fallback_model,
            worktrees,
            store
                .active_workdir()
                .map(|p| p.to_string_lossy().into_owned()),
            store.child_review_expanded,
            store.highlighter.clone(),
            store.workspace_storage_error.is_some(),
            store.expanded_process_folds.clone(),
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
                    if inp.update(cx, |i, cx| i.marked_text_range(window, cx).is_some())
                        || st_ev.read(cx).store.workspace_storage_error.is_some()
                    {
                        return;
                    }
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
            last_placeholder: "Steer this member...".to_owned(),
            last_item_count: 0,
            scroll: ScrollHandle::new(),
            _sub: sub,
        }
    });

    let is_active_work = matches!(
        state,
        RoomMemberState::Thinking
            | RoomMemberState::Streaming
            | RoomMemberState::RunningTools
            | RoomMemberState::PendingApproval
            | RoomMemberState::WaitingUserInput
    );
    let target_key = (thread_id.clone(), member.id.clone());
    let total_items = public_turns.len() + private_turns.len();
    let (steer_input, tools_scroll, needs_sync, placeholder_changed, should_scroll_bottom) = {
        let r = steer_state.read(cx);
        let target_changed = r.synced_target.as_ref() != Some(&target_key);
        let grew = total_items > r.last_item_count;
        (
            r.input.clone(),
            r.scroll.clone(),
            target_changed,
            r.last_placeholder.clone(),
            target_changed || grew,
        )
    };
    let placeholder_text = match (locale, is_active_work) {
        (Locale::EnUs, true) => format!("Steer @{} mid-flight…", member.handle),
        (Locale::ZhCn, true) => format!("向 @{} 发送中途纠偏…", member.handle),
        (Locale::EnUs, false) => format!("Private chat with @{}…", member.handle),
        (Locale::ZhCn, false) => format!("与 @{} 私聊（仅该成员可见）…", member.handle),
    };
    let needs_placeholder = placeholder_changed != placeholder_text;
    if needs_sync {
        steer_input.update(cx, |inp, cx| {
            if needs_placeholder {
                inp.set_placeholder(placeholder_text.clone(), window, cx);
            }
            inp.set_value(draft_steer.clone(), window, cx);
        });
        steer_state.update(cx, |st, _| {
            st.synced_target = Some(target_key);
            st.last_placeholder = placeholder_text;
            st.last_item_count = total_items;
        });
    } else {
        let clear_stale_input = draft_steer.is_empty() && !steer_input.read(cx).value().is_empty();
        if needs_placeholder || clear_stale_input {
            steer_input.update(cx, |inp, cx| {
                if needs_placeholder {
                    inp.set_placeholder(placeholder_text.clone(), window, cx);
                }
                if clear_stale_input {
                    inp.set_value("", window, cx);
                }
            });
            if needs_placeholder {
                steer_state.update(cx, |st, _| st.last_placeholder = placeholder_text);
            }
        }
        if should_scroll_bottom {
            steer_state.update(cx, |st, _| st.last_item_count = total_items);
        }
    }
    if should_scroll_bottom && total_items > 0 {
        tools_scroll.scroll_to_bottom();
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
        tr(locale, "Send private DM to this member", "向该成员发送私聊消息")
    };

    let cancel_tip = tr(locale, "Stop current turn", "中断当前回合");
    let reset_tip = tr(locale, "Reset member context", "重置成员上下文");
    let edit_tip = tr(locale, "Edit member settings", "编辑成员设置");

    let inspector_round_bl = {
        let s = &app_state.read(cx).store;
        s.child_review_expanded && !s.sidebar_open
    };
    let panel = crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id("room-member-inspector")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .size_full()
            .overflow_hidden()
            .bg(palette.bg_canvas),
        inspector_round_bl,
        true,
        window,
        cx,
    )
        // Compact 2-row header matching the main chat header's visual restraint
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .min_w_0()
                .px_4()
                .py_2p5()
                .gap_1p5()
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
                                    palette.icon(14.5),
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
                                                    .child(tr(locale, "Lead", "主控")),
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
                        )
                        // Compact header icon actions: Cancel / Reset / Edit
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    icon_button(
                                        "room-insp-cancel",
                                        LucideIcon::Square,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(cancel_tip)
                                    .tooltip(cancel_tip)
                                    .disabled(!is_active_work)
                                    .on_click(move |_, _, cx| {
                                        st_cancel.update(cx, |s, cx| {
                                            s.store.cancel_room_member(&tid_cancel, &mid_cancel);
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    icon_button(
                                        "room-insp-reset",
                                        LucideIcon::RotateCcw,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(reset_tip)
                                    .tooltip(reset_tip)
                                    .on_click(move |_, _, cx| {
                                        st_reset.update(cx, |s, cx| {
                                            s.store.reset_room_member(&tid_reset, &mid_reset);
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    icon_button(
                                        "room-insp-edit",
                                        LucideIcon::Pencil,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(edit_tip)
                                    .tooltip(edit_tip)
                                    .on_click(move |_, _, cx| {
                                        st_edit.update(cx, |s, cx| {
                                            s.open_edit_room_member_modal_and_probe(
                                                &tid_edit, &mid_edit, cx,
                                            );
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            status_label(status_text, palette.text_secondary, status_dot, palette)
                                .id("room-insp-status")
                                .test_support(),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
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
                        let localized = localize_builtin_role_prompt(role, locale);
                        let full_tip = localized.clone();
                        hdr.child(
                            div()
                                .id("room-insp-role-caption")
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(full_tip.clone()).build(window, cx)
                                })
                                .child(localized),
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
                                "在变更面板查看任务 Worktree 变更",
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
                }),
        )
        // Conversation stream (reusing normal chat timeline components 1:1)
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
                        .py_4()
                        .items_center()
                        .child(
                            v_flex()
                                .w_full()
                                .when(expanded_wide, |c| c.max_w(px(CHAT_MAX_WIDTH)))
                                .min_w_0()
                                .gap_5()
                                .children(render_member_trace_children(
                                    app_state,
                                    &thread_id,
                                    member.backend,
                                    &fallback_model_id,
                                    Some(&room_config),
                                    &public_turns,
                                    &private_turns,
                                    &recent_tools,
                                    expanded_process_folds,
                                    active_workdir.as_deref(),
                                    expanded_wide,
                                    &highlighter,
                                    palette,
                                    locale,
                                )),
                        )
                        .test_support(),
                )
                .vertical_scrollbar(&tools_scroll),
        )
        // Floating private DM / mid-flight steer composer matching main Composer styling
        .child(
            v_flex()
                .flex_shrink_0()
                .w_full()
                .items_center()
                .px_4()
                .pt_2()
                .pb_3()
                .child(
                    v_flex()
                        .id("room-insp-steer-box")
                        .w_full()
                        .when(expanded_wide, |c| c.max_w(px(CHAT_MAX_WIDTH)))
                        .min_w_0()
                        .px_3p5()
                        .pt_2p5()
                        .pb_2()
                        .gap_1p5()
                        .rounded_2xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if focused {
                            palette.border_focus
                        } else {
                            palette.border_subtle
                        })
                        .when(!focused, |card| {
                            card.hover(|s| s.border_color(palette.border))
                        })
                        .child(crate::ui::context_menu::with_textarea_edit_context_menu(
                            Textarea::new(&steer_input)
                                .appearance(false)
                                .bordered(false)
                                .readonly(storage_blocked),
                            &steer_input,
                            app_state,
                        ))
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
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(match (locale, is_active_work) {
                                            (Locale::EnUs, true) => {
                                                format!("Mid-flight steer → @{}", member.handle)
                                            }
                                            (Locale::ZhCn, true) => {
                                                format!("中途插话纠偏 → @{}", member.handle)
                                            }
                                            (Locale::EnUs, false) => {
                                                format!("Private chat → @{} (not shared)", member.handle)
                                            }
                                            (Locale::ZhCn, false) => {
                                                format!("私聊 → @{}（不发到群聊）", member.handle)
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
