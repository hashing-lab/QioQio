use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{ToastLevel, ToastMessage};
use crate::i18n::{UiText, t};
use crate::state::{AppState, PrimaryMode};
use crate::theme::DesktopPalette;
use crate::ui::motion;

/// Fixed width of the floating toast notification stack across Workspace and secondary views.
pub const TOAST_WIDTH_PX: f32 = 340.0;

/// Maximum simultaneously rendered toast cards so long multi-toast bursts stay strictly above
/// the Workspace Composer row even at compact `1024×680` / `20px` font scale.
pub const MAX_VISIBLE_TOASTS: usize = 2;

/// Selects up to `max_visible` toast cards to render simultaneously without dropping or swallowing
/// important errors: `ToastLevel::Error` items always receive top visibility priority, with
/// remaining slots filled by the newest non-error items, preserving chronological order among
/// selected cards. Returns `(visible_cards, hidden_count)`.
#[must_use]
pub fn select_visible_toasts(
    toasts: &[ToastMessage],
    max_visible: usize,
) -> (Vec<ToastMessage>, usize) {
    if toasts.len() <= max_visible {
        return (toasts.to_vec(), 0);
    }
    let mut chosen_indices: Vec<usize> = Vec::with_capacity(max_visible);
    // Pass 1: newest errors first so critical failures are never hidden behind info/success bursts.
    for (idx, t) in toasts.iter().enumerate().rev() {
        if chosen_indices.len() == max_visible {
            break;
        }
        if t.level == ToastLevel::Error {
            chosen_indices.push(idx);
        }
    }
    // Pass 2: newest remaining non-error toasts fill any remaining slots.
    for (idx, t) in toasts.iter().enumerate().rev() {
        if chosen_indices.len() == max_visible {
            break;
        }
        if t.level != ToastLevel::Error {
            chosen_indices.push(idx);
        }
    }
    chosen_indices.sort_unstable();
    let visible: Vec<ToastMessage> = chosen_indices
        .into_iter()
        .map(|i| toasts[i].clone())
        .collect();
    let hidden = toasts.len().saturating_sub(visible.len());
    (visible, hidden)
}

/// UTF-8 character-safe clamping for multi-line toast descriptions.
#[must_use]
pub fn truncate_toast_detail(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars || max_chars == 0 {
        return trimmed.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

/// Elevated floating notification stack positioned cleanly per `PrimaryMode`:
/// - `Workspace`: anchored top-center of the active chat pane below the 48px TitleBar
///   (never occludes right-dock tabs at top-right or Composer Send/Model controls at bottom-right).
/// - Secondary pages (`Settings` / `Resources` / `Integrations`): anchored bottom-right above
///   the lower window inset so page headers and subtabs are never occluded.
pub fn render_toast_stack(
    app_state: &Entity<AppState>,
    toasts: Vec<ToastMessage>,
    primary_mode: PrimaryMode,
    workspace_center_left: Option<f32>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let count = toasts.len();
    let (visible_toasts, hidden_count) = select_visible_toasts(&toasts, MAX_VISIBLE_TOASTS);
    let st_clear = app_state.clone();
    let card_bg = palette.bg_surface_elevated;

    let mut stack = v_flex()
        .id("toast-stack")
        .absolute()
        .w(px(TOAST_WIDTH_PX))
        .gap_1p5();
    stack = match primary_mode {
        PrimaryMode::Workspace => stack
            .top(px(56.0))
            .left(px(workspace_center_left.unwrap_or(16.0)))
            .items_center(),
        PrimaryMode::Settings
        | PrimaryMode::Resources
        | PrimaryMode::Integrations
        | PrimaryMode::CallTrace
        | PrimaryMode::Schedules => stack
            .right_4()
            .bottom_4()
            .items_end(),
    };
    stack
        .when(count >= 2, |stack| {
            stack.child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .when(hidden_count > 0, |row| {
                        row.child(
                            div()
                                .id("toast-overflow-badge")
                                .h(px(22.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded_full()
                                .bg(card_bg)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .when(!palette.is_dark, gpui_kit::Styled::shadow_sm)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child(format!("+{hidden_count}"))
                                .test_support(),
                        )
                    })
                    .child(
                        h_flex()
                            .id("toast-clear-all")
                            .cursor_pointer()
                            .h(px(22.0))
                            .px_2p5()
                            .gap_1()
                            .items_center()
                            .rounded_full()
                            .bg(card_bg)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .when(!palette.is_dark, gpui_kit::Styled::shadow_sm)
                            .text_size(palette.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .hover(|s| {
                                s.bg(palette.bg_row_hover)
                                    .text_color(palette.text_primary)
                            })
                            .on_click(move |_, _, cx| {
                                st_clear.update(cx, |s, cx| {
                                    s.store.clear_toasts();
                                    cx.notify();
                                });
                            })
                            .child(format!("{} ({count})", t(locale, UiText::ToastClearAll)))
                            .test_support(),
                    ),
            )
        })
        .children(visible_toasts.into_iter().map(|toast| {
            let (accent, accent_soft, icon) = match toast.level {
                ToastLevel::Info => (palette.accent, palette.accent_soft, LucideIcon::Info),
                ToastLevel::Success => (
                    palette.success,
                    palette.success_soft,
                    LucideIcon::CircleCheck,
                ),
                ToastLevel::Warning => (
                    palette.warning,
                    palette.warning_soft,
                    LucideIcon::TriangleAlert,
                ),
                ToastLevel::Error => (palette.danger, palette.danger_soft, LucideIcon::CircleX),
            };
            let card_border = match toast.level {
                ToastLevel::Warning | ToastLevel::Error => {
                    accent.opacity(if palette.is_dark { 0.40 } else { 0.32 })
                }
                ToastLevel::Info | ToastLevel::Success => palette.border,
            };
            let tid_dismiss = toast.id.clone();
            let tid_anim = toast.id.clone();
            let tid_prog = toast.id.clone();
            let st_dismiss = app_state.clone();
            let copy_tip = t(locale, UiText::ToastCopyDetail);
            let dismiss_tip = t(locale, UiText::ToastDismiss);
            let detail_clamped = toast
                .detail
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .map(|d| truncate_toast_detail(d, 96));
            let copy_payload = toast
                .detail
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .map(|d| format!("{}: {}", toast.title, d));
            let auto_ms = toast.level.auto_dismiss_ms();

            motion::animate_toast_enter(
                v_flex()
                    .id(ElementId::Name(format!("toast-{}", toast.id).into()))
                    .w_full()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(card_border)
                    .when(!palette.is_dark, gpui_kit::Styled::shadow_lg)
                    .when(palette.is_dark, gpui_kit::Styled::shadow_md)
                    .child(
                        v_flex()
                            .w_full()
                            .px_3p5()
                            .pt_2p5()
                            .pb(px(if auto_ms.is_some() { 8.0 } else { 10.0 }))
                            .gap_1()
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap_2p5()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .size(px(24.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(accent_soft)
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(icon)
                                                    .size(palette.icon(13.5))
                                                    .text_color(accent),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                crate::ui::controls::inline_label(
                                                    toast.title,
                                                    palette.fonts.sm,
                                                    palette,
                                                )
                                                .min_w_0()
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .truncate(),
                                            )
                                            .when(toast.repeat_count > 1, |row| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded_full()
                                                        .bg(palette.bg_surface)
                                                        .border_1()
                                                        .border_color(palette.border_subtle)
                                                        .text_size(palette.fonts.micro)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_muted)
                                                        .child(format!("×{}", toast.repeat_count)),
                                                )
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_0p5()
                                            .flex_shrink_0()
                                            .when_some(copy_payload, |row, payload| {
                                                let tid_copy = toast.id.clone();
                                                row.child(
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("toast-copy-{tid_copy}").into(),
                                                        ))
                                                        .cursor_pointer()
                                                        .size(px(22.0))
                                                        .rounded_md()
                                                        .opacity(0.75)
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(|s| {
                                                            s.opacity(1.0).bg(palette.bg_row_hover)
                                                        })
                                                        .tooltip(move |window, cx| {
                                                            Tooltip::new(copy_tip).build(window, cx)
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    payload.clone(),
                                                                ),
                                                            );
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::Copy)
                                                                .size(palette.icon(12.0))
                                                                .text_color(palette.text_muted),
                                                        )
                                                        .test_support(),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .id(ElementId::Name(
                                                        format!("toast-x-{}", toast.id).into(),
                                                    ))
                                                    .cursor_pointer()
                                                    .size(px(22.0))
                                                    .rounded_md()
                                                    .opacity(0.75)
                                                    .items_center()
                                                    .justify_center()
                                                    .hover(|s| {
                                                        s.opacity(1.0).bg(palette.bg_row_hover)
                                                    })
                                                    .tooltip(move |window, cx| {
                                                        Tooltip::new(dismiss_tip).build(window, cx)
                                                    })
                                                    .on_click(move |_, _, cx| {
                                                        let id = tid_dismiss.clone();
                                                        st_dismiss.update(cx, |s, cx| {
                                                            s.store.dismiss_toast(&id);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        Icon::new(LucideIcon::X)
                                                            .size(palette.icon(13.0))
                                                            .text_color(palette.text_muted),
                                                    )
                                                    .test_support(),
                                            ),
                                    ),
                            )
                            .when_some(detail_clamped, |col, detail| {
                                col.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .pl(px(34.0))
                                        .overflow_hidden()
                                        .truncate()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(detail),
                                )
                            }),
                    )
                    .when_some(auto_ms, |card, ms| {
                        card.child(motion::animate_toast_progress(
                            accent,
                            ms,
                            ElementId::Name(format!("anim-toast-prog-{tid_prog}").into()),
                        ))
                    })
                    .test_support(),
                ElementId::Name(format!("anim-toast-{tid_anim}").into()),
            )
        }))
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_toast_detail_is_utf8_and_cjk_safe() {
        assert_eq!(truncate_toast_detail("  short  ", 160), "short");
        let cjk = "这是一个包含中文与 English 混排的长错误提示文本";
        let clamped = truncate_toast_detail(cjk, 12);
        assert_eq!(clamped.chars().count(), 12);
        assert!(clamped.ends_with('…'));
    }

    #[test]
    fn toast_level_auto_dismiss_timings_keep_errors_sticky() {
        assert_eq!(ToastLevel::Info.auto_dismiss_ms(), Some(4_500));
        assert_eq!(ToastLevel::Success.auto_dismiss_ms(), Some(4_500));
        assert_eq!(ToastLevel::Warning.auto_dismiss_ms(), Some(6_500));
        assert_eq!(ToastLevel::Error.auto_dismiss_ms(), None);
    }

    #[test]
    fn select_visible_toasts_caps_stack_and_prioritizes_errors() {
        let mk = |id: &str, level: ToastLevel| ToastMessage {
            id: id.to_owned(),
            level,
            title: id.to_owned(),
            detail: None,
            repeat_count: 1,
        };
        let all = vec![
            mk("t1", ToastLevel::Error),
            mk("t2", ToastLevel::Info),
            mk("t3", ToastLevel::Success),
            mk("t4", ToastLevel::Warning),
        ];
        let (vis, hidden) = select_visible_toasts(&all, MAX_VISIBLE_TOASTS);
        assert_eq!(hidden, 2);
        assert_eq!(vis.len(), 2);
        assert_eq!(vis[0].id, "t1", "Error toast must never be hidden");
        assert_eq!(vis[1].id, "t4", "Newest non-error fills remaining slot");
    }
}
