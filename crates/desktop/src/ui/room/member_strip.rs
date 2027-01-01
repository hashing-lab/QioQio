//! Compact `36px` horizontal Member Strip rendered directly below `ChatHeader` whenever the
//! active thread is a multi-agent Room (`!participants.is_empty()`).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};

use crate::domain::{RoomMemberState, RoomParticipant, ToastLevel, participant_accent_slot};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};

use super::accents::{
    member_state_dot_color, member_state_label, member_state_short_label, room_accent_colors,
};

fn build_member_context_menu(
    app_state: &Entity<AppState>,
    thread_id: &str,
    member: &RoomParticipant,
    member_count: usize,
    is_default_target: bool,
    locale: Locale,
    palette: DesktopPalette,
) -> ContextMenuBuilder {
    let tid_inspect = thread_id.to_owned();
    let mid_inspect = member.id.clone();
    let st_inspect = app_state.clone();

    let tid_edit = thread_id.to_owned();
    let mid_edit = member.id.clone();
    let st_edit = app_state.clone();

    let tid_lead = thread_id.to_owned();
    let mid_lead = member.id.clone();
    let was_lead = member.is_lead;
    let st_lead = app_state.clone();

    let tid_default = thread_id.to_owned();
    let mid_default = member.id.clone();
    let st_default = app_state.clone();

    let tid_reset = thread_id.to_owned();
    let mid_reset = member.id.clone();
    let st_reset = app_state.clone();

    let tid_remove = thread_id.to_owned();
    let mid_remove = member.id.clone();
    let member_label_for_remove = if !member.display_name.trim().is_empty() {
        format!("@{} ({})", member.handle.trim(), member.display_name.trim())
    } else {
        format!("@{}", member.handle.trim())
    };
    let is_last_member = member_count <= 1;
    let st_remove = app_state.clone();

    ContextMenuBuilder::new(format!("room-member-ctx-{}", member.id))
        .item(
            "inspect",
            tr(locale, "Inspect member", "查看成员详情"),
            Some(LucideIcon::Activity),
            move |_, cx| {
                let _ = &tid_inspect;
                st_inspect.update(cx, |s, cx| {
                    s.store.open_room_member_inspector(&mid_inspect);
                    cx.notify();
                });
            },
        )
        .item(
            "edit",
            tr(locale, "Edit settings…", "编辑成员设置…"),
            Some(LucideIcon::Pencil),
            move |_, cx| {
                st_edit.update(cx, |s, cx| {
                    s.open_edit_room_member_modal_and_probe(&tid_edit, &mid_edit, cx);
                    cx.notify();
                });
            },
        )
        .item(
            "toggle-lead",
            if was_lead {
                tr(locale, "Remove lead role", "取消主控角色")
            } else {
                tr(locale, "Set as room lead", "设为主控")
            },
            Some(LucideIcon::Crown),
            move |_, cx| {
                let next = (!was_lead).then_some(mid_lead.as_str());
                st_lead.update(cx, |s, cx| {
                    let _ = s.store.set_room_lead(&tid_lead, next);
                    cx.notify();
                });
            },
        )
        .when(!is_default_target, |menu| {
            menu.item(
                "set-default",
                tr(locale, "Set as default target", "设为默认回复成员"),
                Some(LucideIcon::AtSign),
                move |_, cx| {
                    st_default.update(cx, |s, cx| {
                        let _ = s
                            .store
                            .set_default_room_target(&tid_default, Some(&mid_default));
                        cx.notify();
                    });
                },
            )
        })
        .item(
            "reset",
            tr(locale, "Reset context", "重置上下文"),
            Some(LucideIcon::RotateCcw),
            move |_, cx| {
                st_reset.update(cx, |s, cx| {
                    s.store.reset_room_member(&tid_reset, &mid_reset);
                    cx.notify();
                });
            },
        )
        .separator()
        .item_full(
            "remove",
            tr(locale, "Remove member", "移除成员"),
            Some(LucideIcon::Trash),
            None,
            ContextMenuTone::Danger,
            false,
            false,
            move |window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                let st_confirm = st_remove.clone();
                let tid_confirm = tid_remove.clone();
                let mid_confirm = mid_remove.clone();
                let member_lbl = member_label_for_remove.clone();
                window.open_alert_dialog(cx, move |dialog, _, cx| {
                    let loc = st_confirm.read(cx).store.active_locale();
                    let st_do = st_confirm.clone();
                    let tid_do = tid_confirm.clone();
                    let mid_do = mid_confirm.clone();
                    let title = match loc {
                        Locale::EnUs => format!("Remove {member_lbl}?"),
                        Locale::ZhCn => format!("移除成员 {member_lbl}？"),
                    };
                    let detail = if is_last_member {
                        tr(
                            loc,
                            "Removing the last member will dissolve this multi-agent Room and return to a single-agent conversation.",
                            "移除最后一位成员将解散当前多智能体协作房间，并退回单 Agent 对话。",
                        )
                    } else {
                        tr(
                            loc,
                            "This member will be removed from the Room roster and their private session context will no longer be routed.",
                            "该成员将从协作房间花名册中移除，后续消息不再路由给该成员。",
                        )
                    };
                    dialog
                        .title(title)
                        .entrance(DialogEntrance::None)
                        .centered()
                        .on_ok(|_, _, _| false)
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .text_color(palette.text_secondary)
                                .child(detail),
                        )
                        .footer(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap_2()
                                .child(
                                    action_button(
                                        "room-strip-remove-cancel",
                                        tr(loc, "Cancel", "取消"),
                                        ControlTone::Ghost,
                                        ControlSize::Default,
                                        &palette,
                                    )
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                    }),
                                )
                                .child(
                                    action_button(
                                        "room-strip-remove-confirm",
                                        tr(loc, "Remove member", "移除成员"),
                                        ControlTone::Danger,
                                        ControlSize::Default,
                                        &palette,
                                    )
                                    .on_click(move |_, window, cx| {
                                        st_do.update(cx, |s, cx| {
                                            if let Err(err) =
                                                s.store.remove_room_member(&tid_do, &mid_do)
                                            {
                                                s.store.push_toast(
                                                    ToastLevel::Warning,
                                                    tr(
                                                        loc,
                                                        "Could not remove member",
                                                        "无法移除成员",
                                                    ),
                                                    Some(err),
                                                );
                                            }
                                            cx.notify();
                                        });
                                        window.close_dialog(cx);
                                    }),
                                ),
                        )
                });
            },
        )
}

/// Renders the compact `36px` horizontal Room Member Strip below `ChatHeader`.
/// Returns `None` for single-agent threads (`participants.is_empty()`) for zero visual noise.
pub fn render_member_strip(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let (thread_id, participants, default_target_id, selected_member_id, runtime_states, locale) = {
        let store = &app_state.read(cx).store;
        let thread = store.active_thread()?;
        let cfg = thread.room_config.as_ref()?;
        if cfg.participants.is_empty() {
            return None;
        }
        let tid = thread.id.clone();
        let default_id = (!cfg.is_broadcast_all_target())
            .then(|| cfg.default_target().map(|p| p.id.clone()))
            .flatten();
        let selected_id = store
            .selected_room_inspector
            .as_ref()
            .filter(|(t, _)| *t == tid)
            .map(|(_, mid)| mid.clone());
        let states: Vec<(RoomMemberState, Option<String>)> = cfg
            .participants
            .iter()
            .map(|p| {
                store
                    .room_member_view(&tid, &p.id)
                    .map(|v| (v.state, v.active_tool.clone()))
                    .unwrap_or((RoomMemberState::Idle, None))
            })
            .collect();
        (
            tid,
            cfg.participants.clone(),
            default_id,
            selected_id,
            states,
            store.active_locale(),
        )
    };

    let scroll = window
        .use_keyed_state("room-member-strip-scroll", cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone();

    let strip_h = px(36.0).max(palette.controls.compact_h + px(8.0));
    let st_add = app_state.clone();
    let tid_add = thread_id.clone();
    let add_tip = tr(locale, "Add collaborator", "添加协作成员");

    let member_count = participants.len();
    let roster_label = format!("{} {member_count}", tr(locale, "Members", "成员"));
    let pal_ctx = *palette;

    let pills = participants
        .into_iter()
        .zip(runtime_states)
        .enumerate()
        .map(|(idx, (member, (state, active_tool)))| {
            let slot = participant_accent_slot(idx);
            let accent = room_accent_colors(slot, palette);
            let dot_color = member_state_dot_color(state, palette);
            let is_selected = selected_member_id.as_deref() == Some(member.id.as_str());
            let is_default = default_target_id.as_deref() == Some(member.id.as_str());
            let is_ro = member.effective_read_only();

            let activity_hint = active_tool
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| member_state_short_label(state, locale).map(str::to_owned));

            let tip = {
                let mut lines = vec![format!(
                    "@{} · {} ({})",
                    member.handle,
                    member.display_name,
                    member.backend.display_name()
                )];
                if let Some(model) = member
                    .model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    lines.push(format!("{}: {model}", tr(locale, "Model", "模型")));
                }
                let status_line = match active_tool.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(tool) => format!("{} · {tool}", member_state_label(state, locale)),
                    None => member_state_label(state, locale).to_owned(),
                };
                lines.push(status_line);
                if member.is_lead {
                    lines.push(tr(locale, "Room lead", "群聊主持人").to_owned());
                }
                if is_default {
                    lines.push(tr(locale, "Default recipient", "默认接收成员").to_owned());
                }
                if is_ro {
                    lines.push(tr(locale, "Read-only (Native)", "只读模式（原生）").to_owned());
                }
                lines.push(
                    tr(
                        locale,
                        "Click to inspect · Right-click for actions",
                        "点击查看详情 · 右键管理成员",
                    )
                    .to_owned(),
                );
                lines.join("\n")
            };

            let st_click = app_state.clone();
            let mid_click = member.id.clone();

            let st_edit = app_state.clone();
            let tid_edit = thread_id.clone();
            let mid_edit = member.id.clone();

            let st_ctx = app_state.clone();
            let tid_ctx = thread_id.clone();
            let member_ctx = member.clone();

            let pill_bg = if is_selected {
                accent.bg
            } else {
                gpui_kit::transparent_black()
            };
            let pill_border = if is_selected {
                accent.fg.opacity(0.6)
            } else if state != RoomMemberState::Idle {
                accent.border
            } else {
                gpui_kit::transparent_black()
            };

            let edit_tip = tr(locale, "Edit member", "编辑成员");
            let pill_group: gpui_kit::SharedString = format!("room-pill-grp-{}", member.id).into();

            h_flex()
                .id(ElementId::Name(format!("room-member-pill-{}", member.id).into()))
                .group(pill_group.clone())
                .flex_shrink_0()
                .cursor_pointer()
                .h(px(26.0).max(palette.controls.compact_h - px(2.0)))
                .pl_2()
                .pr_1p5()
                .gap_1p5()
                .items_center()
                .rounded(palette.controls.radius_md)
                .bg(pill_bg)
                .border_1()
                .border_color(pill_border)
                .hover(|s| s.border_color(accent.border).bg(accent.bg))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(move |_, _, cx| {
                    st_click.update(cx, |s, cx| {
                        s.store.open_room_member_inspector(&mid_click);
                        cx.notify();
                    });
                })
                .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    let menu = build_member_context_menu(
                        &st_ctx,
                        &tid_ctx,
                        &member_ctx,
                        member_count,
                        is_default,
                        locale,
                        pal_ctx,
                    );
                    open_context_menu(&st_ctx, ev.position, menu, window, cx);
                })
                .child(render_agent_runtime_icon(
                    member.backend,
                    palette.icon(13.0),
                    palette,
                ))
                .child(
                    inline_label(format!("@{}", member.handle), palette.fonts.xs, palette)
                        .min_w_0()
                        .max_w(px(128.0))
                        .truncate()
                        .font_weight(if is_selected || member.is_lead {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_selected {
                            accent.fg
                        } else {
                            palette.text_primary
                        }),
                )
                .child(
                    div()
                        .id(ElementId::Name(
                            format!("room-member-dot-{}", member.id).into(),
                        ))
                        .flex_shrink_0()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(dot_color)
                        .test_support(),
                )
                .when(member.is_lead, |pill| {
                    pill.child(
                        Icon::new(LucideIcon::Crown)
                            .size(palette.icon(11.0))
                            .text_color(palette.warning),
                    )
                })
                .when_some(activity_hint, |pill, hint| {
                    pill.child(
                        div()
                            .max_w(px(88.0))
                            .truncate()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(hint),
                    )
                })
                .child(
                    div()
                        .id(ElementId::Name(format!("room-member-edit-{}", member.id).into()))
                        .flex_shrink_0()
                        .size(px(18.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(if is_selected { 0.7 } else { 0.28 })
                        .group_hover(pill_group, |s| s.opacity(0.8))
                        .hover(|s| s.opacity(1.0).bg(palette.action_hover()))
                        .tooltip(move |window, cx| Tooltip::new(edit_tip).build(window, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            st_edit.update(cx, |s, cx| {
                                s.open_edit_room_member_modal_and_probe(&tid_edit, &mid_edit, cx);
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Pencil)
                                .size(palette.icon(10.5))
                                .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .test_support()
        });

    let strip = h_flex()
        .id("room-member-strip")
        .w_full()
        .h(strip_h)
        .flex_shrink_0()
        .px_3()
        .gap_2()
        .items_center()
        .justify_between()
        .bg(palette.bg_canvas)
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            inline_label(roster_label, palette.fonts.micro, palette)
                .flex_shrink_0()
                .text_color(palette.text_muted),
        )
        .child(
            h_flex()
                .id("room-member-strip-scroll")
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap_1p5()
                .overflow_x_scroll()
                .track_scroll(&scroll)
                .children(pills),
        )
        .child(
            icon_button(
                "room-add-member-btn",
                LucideIcon::Plus,
                ControlSize::Compact,
                palette,
            )
            .flex_shrink_0()
            .accessibility_label(add_tip)
            .tooltip(add_tip)
            .on_click(move |_, _, cx| {
                st_add.update(cx, |s, cx| {
                    s.store.open_add_room_member_modal(&tid_add);
                    cx.notify();
                });
            }),
        )
        .test_support();

    Some(strip.into_any_element())
}
