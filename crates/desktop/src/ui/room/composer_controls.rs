//! Compact Composer footer controls shown ONLY on multi-agent Room threads:
//! - Default-routing target popover (`→ @handle`)
//! - Task-scoped isolated Git worktree toggle pill (`Worktree`)
//! - Pure busy-target steer detector so busy siblings never block idle targets

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, px,
};

use crate::domain::{
    MemberRuntimeView, RoomConfig, RoomTaskIsolation, participant_accent_slot,
};
use crate::i18n::{Locale, tr};
use crate::state::app_state::parse_room_mentions;
use crate::state::{AppState, DesktopStore};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::controls::{
    bubble_menu_row, bubble_section_heading, inline_label, style_floating_bubble,
    toolbar_select_trigger,
};
use crate::ui::motion;
use crate::ui::popover::FloatingPopover;

use super::accents::room_accent_colors;

/// Returns `Some(handle)` when the current Room composer draft explicitly (or via default target)
/// routes to a single participant that is currently executing active work, signaling a non-blocking
/// `Steer` cue on the composer send button.
#[must_use]
pub fn resolve_room_busy_steer_target(
    store: &DesktopStore,
    thread_id: &str,
    cfg: &RoomConfig,
    draft: &str,
) -> Option<String> {
    let trimmed = draft.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let parsed = parse_room_mentions(trimmed, &cfg.participants);
    let targets: Vec<(&str, &str)> = if !parsed.member_ids.is_empty() {
        parsed
            .member_ids
            .iter()
            .zip(parsed.handles.iter())
            .map(|(id, h)| (id.as_str(), h.as_str()))
            .collect()
    } else {
        cfg.default_target()
            .map(|p| vec![(p.id.as_str(), p.handle.as_str())])
            .unwrap_or_default()
    };
    if targets.len() == 1 {
        let (mid, handle) = targets[0];
        let busy = store
            .room_member_view(thread_id, mid)
            .is_some_and(MemberRuntimeView::is_active_work);
        if busy {
            return Some(handle.to_owned());
        }
    }
    None
}

/// Compact routing target selector (`→ @lead` / `→ @coder` / `→ @all`) in the Composer footer.
/// Dynamically reflects any explicit `@handle` / `@all` mentions in `draft`, while clicking the
/// pill still opens the popover to change the session's default routing target.
pub fn build_room_target_popover(
    app_state: &Entity<AppState>,
    thread_id: String,
    cfg: RoomConfig,
    draft: &str,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let parsed = parse_room_mentions(draft.trim(), &cfg.participants);
    let (label, leading, accent, trigger_tip) = if parsed.broadcast_all {
        let count = cfg.participants.len();
        let accent = room_accent_colors(0, &palette);
        let tip = tr(
            locale,
            "This message will broadcast to @all members (click to change default target)",
            "本次消息将同时发送给 @all 全员（点击可切换默认路由目标）",
        )
        .to_owned();
        (format!("→ @all ({count})"), None, accent, tip)
    } else if !parsed.member_ids.is_empty() {
        let first_id = &parsed.member_ids[0];
        let first_idx = cfg.participant_index(first_id).unwrap_or(0);
        let first_member = cfg.participants.get(first_idx);
        let accent = room_accent_colors(participant_accent_slot(first_idx), &palette);
        let leading = first_member.map(|m| {
            render_agent_runtime_icon(m.backend, palette.controls.icon_sm, &palette)
                .into_any_element()
        });
        let label = if parsed.handles.len() == 1 {
            format!("→ @{}", parsed.handles[0])
        } else {
            format!("→ @{} +{}", parsed.handles[0], parsed.handles.len() - 1)
        };
        let joined: String = parsed
            .handles
            .iter()
            .map(|h| format!("@{h}"))
            .collect::<Vec<_>>()
            .join(", ");
        let tip = match locale {
            Locale::EnUs => {
                format!("Sending to {joined} (click to change default target)")
            }
            Locale::ZhCn => {
                format!("本次将发送给 {joined}（点击可切换默认路由目标）")
            }
        };
        (label, leading, accent, tip)
    } else {
        let default_member = cfg.default_target().cloned();
        let default_idx = default_member
            .as_ref()
            .and_then(|m| cfg.participant_index(&m.id))
            .unwrap_or(0);
        let accent = room_accent_colors(participant_accent_slot(default_idx), &palette);
        let label = default_member
            .as_ref()
            .map(|m| format!("→ @{}", m.handle))
            .unwrap_or_else(|| "→ @all".to_owned());
        let leading = default_member.as_ref().map(|m| {
            render_agent_runtime_icon(m.backend, palette.controls.icon_sm, &palette)
                .into_any_element()
        });
        let tip = tr(
            locale,
            "Default recipient when no @handle is mentioned",
            "未 @ 指定成员时的默认路由目标",
        )
        .to_owned();
        (label, leading, accent, tip)
    };

    let trigger_btn = toolbar_select_trigger(
        "cmp-room-target-btn",
        leading,
        label,
        None,
        Some(accent.bg),
        accent.fg,
        Some(px(164.0)),
        &palette,
    )
    .tooltip(trigger_tip);

    let app = app_state.clone();
    FloatingPopover::new("cmp-room-target-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let current_default_id = cfg.default_target().map(|p| p.id.clone());
            let has_lead = cfg.lead().is_some();
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .w(px(248.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Default Routing Target", "默认路由成员"),
                            &palette,
                        ))
                        .children(cfg.participants.iter().map(|member| {
                            let is_sel = current_default_id.as_deref() == Some(member.id.as_str());
                            let st = app.clone();
                            let tid = thread_id.clone();
                            let mid = member.id.clone();
                            let pop_close = pop.clone();
                            let meta = if member.is_lead {
                                Some("Lead".into())
                            } else {
                                Some(member.backend.display_name().into())
                            };
                            bubble_menu_row(
                                ElementId::Name(format!("pop-room-target-{}", member.id).into()),
                                Some(render_agent_runtime_icon(
                                    member.backend,
                                    palette.controls.icon_sm,
                                    &palette,
                                )),
                                format!("@{}", member.handle),
                                meta,
                                None,
                                is_sel,
                                Some(palette.mono_font_family),
                                &palette,
                                move |window, cx| {
                                    st.update(cx, |s, cx| {
                                        if has_lead {
                                            let _ = s.store.set_room_lead(&tid, None);
                                        }
                                        let _ = s.store.set_default_room_target(&tid, Some(&mid));
                                        cx.notify();
                                    });
                                    pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            )
                        })),
                    &palette,
                ),
                "anim-pop-room-target",
                Placement::Top,
            )
        })
}

/// Compact task-scoped isolated worktree toggle pill for the next Room message send.
pub fn render_room_worktree_toggle(
    app_state: &Entity<AppState>,
    isolation: RoomTaskIsolation,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let active = isolation == RoomTaskIsolation::Worktree;
    let st = app_state.clone();
    let tip = tr(
        locale,
        "Run the next message in a task-scoped isolated Git worktree (auto-resets after send)",
        "下一次发送在任务级隔离 Git Worktree 中执行（发送后自动复位为共享目录）",
    );
    let fg = if active {
        palette.accent
    } else {
        palette.text_secondary
    };
    let bg = if active {
        palette.accent_soft
    } else {
        gpui_kit::transparent_black()
    };
    let border = if active {
        palette.accent.opacity(0.45)
    } else {
        palette.border_subtle
    };

    h_flex()
        .id("cmp-room-worktree-toggle")
        .cursor_pointer()
        .h(palette.controls.compact_h)
        .px_2()
        .gap_1()
        .items_center()
        .rounded(palette.controls.radius_sm)
        .bg(bg)
        .border_1()
        .border_color(border)
        .hover(|s| s.bg(palette.action_hover()))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st.update(cx, |s, cx| {
                s.store.toggle_room_next_isolation();
                cx.notify();
            });
        })
        .child(
            Icon::new(LucideIcon::GitBranch)
                .size(palette.controls.icon_sm)
                .text_color(fg),
        )
        .child(
            inline_label(tr(locale, "Worktree", "工作树"), palette.fonts.xs, palette)
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg),
        )
        .test_support()
}
