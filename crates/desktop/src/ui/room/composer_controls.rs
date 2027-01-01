//! Compact Composer footer controls shown ONLY on multi-agent Room threads:
//! - Default-routing target popover (`→ @handle`)
//! - Task-scoped isolated Git worktree toggle pill (`Worktree`)
//! - Pure busy-target steer detector so busy siblings never block idle targets

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, px,
};

use crate::domain::{
    MemberRuntimeView, ROOM_TARGET_ALL, RoomConfig, RoomTaskIsolation, participant_accent_slot,
};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, DesktopStore};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::controls::{
    bubble_divider, bubble_menu_row, bubble_section_heading, inline_label, style_floating_bubble,
    toolbar_select_trigger,
};
use crate::ui::motion;
use crate::ui::popover::FloatingPopover;

use super::accents::room_accent_colors;

/// Returns `Some(handle)` when the explicitly selected Room composer recipient is a single
/// participant that is currently executing active work, signaling a non-blocking `Steer` cue on
/// the composer send button. Inline `@handle` mentions in `draft` NEVER override the selected
/// recipient.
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
    let targets = cfg.selected_targets();
    if targets.is_empty() {
        return None;
    }
    let all_busy = targets.iter().all(|target| {
        store
            .room_member_view(thread_id, &target.id)
            .is_some_and(MemberRuntimeView::is_active_work)
    });
    if all_busy {
        if targets.len() == 1 {
            return Some(targets[0].handle.clone());
        }
        return Some("all".to_owned());
    }
    None
}

fn room_target_trigger_presentation(
    cfg: &RoomConfig,
    is_all: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> (
    String,
    Option<gpui_kit::AnyElement>,
    super::accents::RoomAccentColors,
    String,
) {
    if is_all {
        let count = cfg.participants.len();
        let accent = room_accent_colors(0, palette);
        let leading = Some(
            Icon::new(LucideIcon::Users)
                .size(palette.controls.icon_sm)
                .text_color(accent.fg)
                .into_any_element(),
        );
        let label = format!("→ @all ({count})");
        let tip = format!(
            "{label} · {}",
            tr(
                locale,
                "Sending to all members (typing @ in text only mentions members without changing this)",
                "发送给全体成员（输入 @ 仅在消息中提及成员，不会切换此处目标）",
            )
        );
        (label, leading, accent, tip)
    } else {
        let default_member = cfg.default_target().cloned();
        let default_idx = default_member
            .as_ref()
            .and_then(|m| cfg.participant_index(&m.id))
            .unwrap_or(0);
        let accent = room_accent_colors(participant_accent_slot(default_idx), palette);
        let label = default_member
            .as_ref()
            .map(|m| format!("→ @{}", m.handle))
            .unwrap_or_else(|| "→ @all".to_owned());
        let leading = default_member.as_ref().map(|m| {
            render_agent_runtime_icon(m.backend, palette.controls.icon_sm, palette)
                .into_any_element()
        });
        let tip = format!(
            "{label} · {}",
            tr(
                locale,
                "Current recipient (typing @ in text only mentions members without changing this)",
                "当前发送目标（输入 @ 仅在消息中提及成员，不会切换此处目标）",
            )
        );
        (label, leading, accent, tip)
    }
}

/// Compact explicit recipient selector (`→ @lead` / `→ @coder` / `→ @all`) in the Composer footer.
/// Stays strictly decoupled from inline `@handle` mentions typed in the composer draft so users
/// can instruct the current recipient to delegate work to another member without hijacking routing.
pub fn build_room_target_popover(
    app_state: &Entity<AppState>,
    thread_id: String,
    cfg: RoomConfig,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let is_all = cfg.is_broadcast_all_target();
    let (label, leading, accent, trigger_tip) =
        room_target_trigger_presentation(&cfg, is_all, locale, &palette);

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
    .accessibility_label(trigger_tip.clone())
    .tooltip(trigger_tip);

    let app = app_state.clone();
    FloatingPopover::new("cmp-room-target-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let current_default_id = (!is_all)
                .then(|| cfg.default_target().map(|p| p.id.clone()))
                .flatten();
            let member_count = cfg.participants.len();
            let st_all = app.clone();
            let tid_all = thread_id.clone();
            let pop_all = pop.clone();
            let all_meta: gpui_kit::SharedString = match locale {
                Locale::EnUs => format!("All ({member_count})").into(),
                Locale::ZhCn => format!("全员 ({member_count})").into(),
            };
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .w(px(248.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Send To", "发送给"),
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
                                        let _ = s.store.set_default_room_target(&tid, Some(&mid));
                                        cx.notify();
                                    });
                                    pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            )
                        }))
                        .when(member_count > 1, |menu| {
                            menu.child(bubble_divider(&palette)).child(bubble_menu_row(
                                "pop-room-target-all",
                                Some(
                                    Icon::new(LucideIcon::Users)
                                        .size(palette.controls.icon_sm)
                                        .text_color(palette.text_secondary)
                                        .into_any_element(),
                                ),
                                ROOM_TARGET_ALL,
                                Some(all_meta),
                                None,
                                is_all,
                                Some(palette.mono_font_family),
                                &palette,
                                move |window, cx| {
                                    st_all.update(cx, |s, cx| {
                                        let _ = s.store.set_default_room_target(
                                            &tid_all,
                                            Some(ROOM_TARGET_ALL),
                                        );
                                        cx.notify();
                                    });
                                    pop_all.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            ))
                        }),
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
