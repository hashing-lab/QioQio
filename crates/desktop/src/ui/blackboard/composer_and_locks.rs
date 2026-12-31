//! Inline structured Blackboard Entry Composer/Editor & Active Intent Locks banner.

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_core::{BlackboardEntryKind, BlackboardLayer, IntentClaim};

use crate::i18n::{Locale, tr};
use crate::state::blackboard::intent_remaining_ttl;
use crate::state::{AppState, BlackboardUiState};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

use super::{
    BlackboardInputs, kind_visual, layer_visual, render_soft_pill, render_truncation_footer,
};

pub(super) fn render_entry_composer(
    app_state: &Entity<AppState>,
    ui: &BlackboardUiState,
    inputs: BlackboardInputs<'_>,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let is_editing = ui.editing_key.is_some();
    let can_save = !inputs.key_input.read(cx).value().trim().is_empty();
    let st_save = app_state.clone();
    let st_cancel = app_state.clone();
    let key_in = inputs.key_input.clone();
    let val_in = inputs.value_input.clone();
    let key_in_sub = inputs.key_input.clone();
    let val_in_sub = inputs.value_input.clone();
    let draft_layer = ui.draft_layer;
    let draft_kind = ui.draft_kind;

    let layers = [
        (BlackboardLayer::Core, "Core"),
        (BlackboardLayer::Working, "Working"),
        (BlackboardLayer::Archive, "Archive"),
    ];
    let kinds = [
        (BlackboardEntryKind::Fact, "Fact"),
        (BlackboardEntryKind::Finding, "Finding"),
        (BlackboardEntryKind::Hint, "Hint"),
        (BlackboardEntryKind::Intent, "Intent"),
    ];

    v_flex()
        .id("bb-entry-composer")
        .test_support()
        .w_full()
        .p_3()
        .gap_2p5()
        .rounded_lg()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border_focus.opacity(0.6))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(if is_editing {
                            tr(locale, "Edit blackboard entry", "编辑黑板条目")
                        } else {
                            tr(locale, "New blackboard entry", "新建黑板条目")
                        }),
                )
                .child(
                    icon_button("bb-composer-close", LucideIcon::X, ControlSize::Compact, palette)
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.store.blackboard_ui.composer_open = false;
                                s.store.blackboard_ui.editing_key = None;
                                cx.notify();
                            });
                        }),
                ),
        )
        // Layer & Kind selectors
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(h_flex().gap_1().children(layers.into_iter().map(|(l, lbl)| {
                    let active = draft_layer == l;
                    let st = app_state.clone();
                    let (_, fg, bg) = layer_visual(l, palette);
                    div()
                        .id(ElementId::Name(format!("bb-draft-layer-{lbl}").into()))
                        .cursor_pointer()
                        .px_2()
                        .py(px(2.5))
                        .rounded_md()
                        .text_size(palette.fonts.micro)
                        .font_weight(if active {
                            gpui_kit::FontWeight::SEMIBOLD
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .bg(if active { bg } else { palette.bg_surface })
                        .border_1()
                        .border_color(if active {
                            fg.opacity(0.5)
                        } else {
                            palette.border_subtle
                        })
                        .text_color(if active { fg } else { palette.text_muted })
                        .on_click(move |_, _, cx| {
                            st.update(cx, |s, cx| {
                                s.store.blackboard_ui.draft_layer = l;
                                cx.notify();
                            });
                        })
                        .child(lbl)
                        .test_support()
                })))
                .child(div().w(px(1.0)).h(px(14.0)).bg(palette.border_subtle))
                .child(h_flex().gap_1().children(kinds.into_iter().map(|(k, lbl)| {
                    let active = draft_kind == k;
                    let st = app_state.clone();
                    let (_, fg, bg) = kind_visual(k, palette);
                    div()
                        .id(ElementId::Name(format!("bb-draft-kind-{lbl}").into()))
                        .cursor_pointer()
                        .px_2()
                        .py(px(2.5))
                        .rounded_md()
                        .text_size(palette.fonts.micro)
                        .font_weight(if active {
                            gpui_kit::FontWeight::SEMIBOLD
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .bg(if active { bg } else { palette.bg_surface })
                        .border_1()
                        .border_color(if active {
                            fg.opacity(0.5)
                        } else {
                            palette.border_subtle
                        })
                        .text_color(if active { fg } else { palette.text_muted })
                        .on_click(move |_, _, cx| {
                            st.update(cx, |s, cx| {
                                s.store.blackboard_ui.draft_kind = k;
                                cx.notify();
                            });
                        })
                        .child(lbl)
                        .test_support()
                }))),
        )
        // Key input
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "Key", "键名 Key")),
                )
                .child(crate::ui::context_menu::with_input_edit_context_menu(
                    Input::new(&key_in).small(),
                    &key_in,
                    app_state,
                ))
                .when(!can_save, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "Key is required before saving.",
                                "请先填写键名后再写入黑板。",
                            )),
                    )
                }),
        )
        // Value input
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "Value (plain text or JSON)", "值（纯文本或 JSON）")),
                )
                .child(crate::ui::context_menu::with_input_edit_context_menu(
                    Input::new(&val_in).small(),
                    &val_in,
                    app_state,
                )),
        )
        // Action row
        .child(
            h_flex()
                .justify_end()
                .gap_1p5()
                .child(
                    action_button(
                        "bb-composer-save",
                        if is_editing {
                            tr(locale, "Update", "保存修改")
                        } else {
                            tr(locale, "Save entry", "写入黑板")
                        },
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Check))
                    .disabled(!can_save)
                    .on_click(move |_, window, cx| {
                        let key_str = key_in_sub.read(cx).value().to_string();
                        if key_str.trim().is_empty() {
                            return;
                        }
                        let val_str = val_in_sub.read(cx).value().to_string();
                        let ok = st_save.update(cx, |s, cx| {
                            s.save_blackboard_entry_live(
                                &key_str,
                                &val_str,
                                draft_layer,
                                draft_kind,
                                cx,
                            )
                        });
                        if ok {
                            key_in_sub.update(cx, |i, cx| i.set_value("", window, cx));
                            val_in_sub.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    }),
                ),
        )
        .into_any_element()
}

pub(super) fn render_intent_locks_banner(
    app_state: &Entity<AppState>,
    intents: &[IntentClaim],
    now: chrono::DateTime<Utc>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .id("bb-intent-locks-banner")
        .test_support()
        .w_full()
        .p_2p5()
        .gap_2()
        .rounded_lg()
        .bg(palette.warning_soft)
        .border_1()
        .border_color(palette.warning.opacity(0.28))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Lock)
                                .size(palette.icon(13.0))
                                .text_color(palette.warning),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::EnUs => {
                                        format!("Active intent locks ({})", intents.len())
                                    }
                                    Locale::ZhCn => {
                                        format!("活跃意图租约锁 ({})", intents.len())
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "Exclusive leases", "排他租约")),
                ),
        )
        .children(intents.iter().take(8).enumerate().map(|(idx, claim)| {
            let (rem_secs, ratio) = intent_remaining_ttl(claim, now);
            let expired = rem_secs <= 0;
            let st_rel = app_state.clone();
            let k_rel = claim.key.clone();
            let owner_rel = claim.owner.as_str().to_owned();
            let pct_w = (ratio * 100.0).clamp(4.0, 100.0);

            v_flex()
                .w_full()
                .py_1p5()
                .gap_1()
                .when(idx > 0, |row| {
                    row.border_t_1().border_color(palette.warning.opacity(0.22))
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(claim.key.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(render_soft_pill(
                                    claim.owner.as_str().to_owned(),
                                    palette.purple_soft,
                                    palette.purple,
                                    palette.purple.opacity(0.24),
                                    palette,
                                ))
                                .child(
                                    div()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .text_color(if expired {
                                            palette.danger
                                        } else {
                                            palette.warning
                                        })
                                        .child(if expired {
                                            tr(locale, "expired", "已过期").to_owned()
                                        } else {
                                            format!("{rem_secs}s")
                                        }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("bb-release-lock-{}", claim.key).into(),
                                        ),
                                        tr(locale, "Release", "释放"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_rel.update(cx, |s, cx| {
                                            s.release_blackboard_lock_live(&k_rel, &owner_rel, cx);
                                        });
                                    }),
                                ),
                        ),
                )
                .when_some(claim.note.as_deref().filter(|n| !n.trim().is_empty()), |card, note| {
                    card.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(note.to_owned()),
                    )
                })
                // Subtle TTL progress bar
                .child(
                    div()
                        .w_full()
                        .h(px(3.0))
                        .rounded_full()
                        .bg(palette.bg_surface_elevated)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(pct_w / 100.0))
                                .rounded_full()
                                .bg(if expired {
                                    palette.danger
                                } else {
                                    palette.warning
                                }),
                        ),
                )
        }))
        .when(intents.len() > 8, |col| {
            col.child(render_truncation_footer(8, intents.len(), locale, palette))
        })
        .into_any_element()
}
