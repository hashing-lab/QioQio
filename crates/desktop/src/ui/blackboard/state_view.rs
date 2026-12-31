//! State & Locks sub-view for the Blackboard panel:
//! - Collapsible structured Entry Composer / inline Editor (`Layer` + `Kind` + `Key` + `Value`)
//! - Active `IntentClaim` lease locks banner with live TTL progress bar & Release action
//! - Live search bar + `Core / Working / Archive` & `Kind` filter chips + internal-keys toggle
//! - Tiered entry cards with left accent bar, syntax-highlighted JSON expansion, Copy/Edit/Move/Delete.

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use qioqio_core::{BlackboardEntry, BlackboardLayer};

use crate::i18n::{Locale, tr};
use crate::state::blackboard::{
    format_blackboard_value_pretty, format_blackboard_value_preview, format_relative_age,
};
use crate::state::{
    AppState, BlackboardKindFilter, BlackboardLayerFilter, BlackboardSnapshot, BlackboardUiState,
};
use crate::theme::DesktopPalette;
use crate::ui::code_view::render_selectable_code_body_compact;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

use super::composer_and_locks::{render_entry_composer, render_intent_locks_banner};
use super::{
    BlackboardInputs, kind_visual, layer_visual, render_soft_pill, render_subtab_empty_card,
    render_truncation_footer,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_state_view(
    app_state: &Entity<AppState>,
    snapshot: &BlackboardSnapshot,
    ui: &BlackboardUiState,
    inputs: BlackboardInputs<'_>,
    _expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let now = Utc::now();
    let query = ui.search_query.trim().to_ascii_lowercase();
    let internal_count = snapshot.internal_entry_count();

    let mut filtered: Vec<&BlackboardEntry> = snapshot
        .entries
        .iter()
        .filter(|e| ui.show_internal_keys || !BlackboardSnapshot::is_internal_key(&e.key))
        .filter(|e| ui.layer_filter.matches(e.layer))
        .filter(|e| ui.kind_filter.matches(e.kind))
        .filter(|e| {
            if query.is_empty() {
                return true;
            }
            let val_str = format_blackboard_value_preview(&e.value, 240);
            e.key.to_ascii_lowercase().contains(&query)
                || e.author.as_str().to_ascii_lowercase().contains(&query)
                || val_str.to_ascii_lowercase().contains(&query)
        })
        .collect();

    // Sort: Core -> Working -> Archive, then newest updated_at first, then key ascending.
    filtered.sort_by(|a, b| {
        let rank = |l: BlackboardLayer| match l {
            BlackboardLayer::Core => 0u8,
            BlackboardLayer::Working => 1u8,
            BlackboardLayer::Archive => 2u8,
        };
        rank(a.layer)
            .cmp(&rank(b.layer))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.key.cmp(&b.key))
    });

    v_flex()
        .w_full()
        .gap_3()
        // 1. Inline Composer / Edit card (when toggled open)
        .when(ui.composer_open || ui.editing_key.is_some(), |col| {
            col.child(render_entry_composer(
                app_state, ui, inputs, locale, palette, cx,
            ))
        })
        // 2. Active Intent Locks banner (only when locks exist)
        .when(!snapshot.intents.is_empty(), |col| {
            col.child(render_intent_locks_banner(
                app_state,
                &snapshot.intents,
                now,
                locale,
                palette,
            ))
        })
        // 3. Search + Filter toolbar
        .child(render_filter_toolbar(
            app_state,
            ui,
            inputs.search_input,
            internal_count,
            _expanded_wide,
            locale,
            palette,
        ))
        // 4. Entry list or filtered empty state
        .child(if filtered.is_empty() {
            render_subtab_empty_card(
                LucideIcon::Search,
                tr(locale, "No matching entries", "暂无匹配的黑板条目"),
                if internal_count > 0 && !ui.show_internal_keys {
                    tr(
                        locale,
                        "Only internal frontier/evidence entries exist. Toggle 'Internal' above or switch to Ledger / Matrix tabs.",
                        "当前仅包含内部账本或矩阵记录，可点击上方「内部键」查看，或切换到「账本 / 矩阵」标签页。",
                    )
                } else {
                    tr(
                        locale,
                        "Adjust your search filter or click 'New' to record a shared fact.",
                        "可清空筛选条件，或点击右上角「新建」添加一条共享记录。",
                    )
                },
                palette,
            )
        } else {
            let total_filtered = filtered.len();
            v_flex()
                .w_full()
                .gap_2()
                .children(filtered.into_iter().take(80).map(|entry| {
                    render_entry_card(app_state, entry, ui, inputs, now, locale, palette)
                }))
                .when(total_filtered > 80, |col| {
                    col.child(render_truncation_footer(80, total_filtered, locale, palette))
                })
                .into_any_element()
        })
        .into_any_element()
}

fn render_filter_toolbar(
    app_state: &Entity<AppState>,
    ui: &BlackboardUiState,
    search_input: &Entity<gpui_kit::component::input::InputState>,
    internal_count: usize,
    expanded_wide: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_internal = app_state.clone();
    let show_internal = ui.show_internal_keys;

    let layer_chips = h_flex()
        .items_center()
        .gap_1()
        .children(BlackboardLayerFilter::ALL.into_iter().map(|lf| {
            let active = ui.layer_filter == lf;
            let st = app_state.clone();
            div()
                .id(ElementId::Name(format!("bb-filter-layer-{lf:?}").into()))
                .test_support()
                .cursor_pointer()
                .px_2()
                .py(px(2.5))
                .rounded_md()
                .bg(if active {
                    palette.accent_soft
                } else {
                    palette.bg_surface
                })
                .border_1()
                .border_color(if active {
                    palette.accent.opacity(0.38)
                } else {
                    palette.border_subtle
                })
                .text_size(palette.fonts.micro)
                .font_weight(if active {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if active {
                    palette.accent
                } else {
                    palette.text_secondary
                })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.blackboard_ui.layer_filter = lf;
                        cx.notify();
                    });
                })
                .child(lf.label_for(locale))
        }));

    let kind_chips = h_flex()
        .items_center()
        .gap_1()
        .children(BlackboardKindFilter::ALL.into_iter().skip(1).map(|kf| {
            let active = ui.kind_filter == kf;
            let st = app_state.clone();
            div()
                .id(ElementId::Name(format!("bb-filter-kind-{kf:?}").into()))
                .test_support()
                .cursor_pointer()
                .px_2()
                .py(px(2.5))
                .rounded_md()
                .bg(if active {
                    palette.bg_row_active
                } else {
                    palette.bg_surface
                })
                .border_1()
                .border_color(if active {
                    palette.border_focus.opacity(0.45)
                } else {
                    palette.border_subtle
                })
                .text_size(palette.fonts.micro)
                .text_color(if active {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.blackboard_ui.kind_filter = if active {
                            BlackboardKindFilter::All
                        } else {
                            kf
                        };
                        cx.notify();
                    });
                })
                .child(kf.label_for(locale))
        }));

    v_flex()
        .w_full()
        .gap_2()
        // Search box
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(div().flex_1().min_w_0().child(
                    crate::ui::context_menu::with_input_edit_context_menu(
                        Input::new(search_input).small(),
                        search_input,
                        app_state,
                    ),
                ))
                .when(internal_count > 0, |row| {
                    row.child(
                        div()
                            .id("bb-toggle-internal-keys")
                            .test_support()
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_2()
                            .h(palette.controls.compact_h)
                            .rounded_md()
                            .flex()
                            .items_center()
                            .gap_1()
                            .bg(if show_internal {
                                palette.accent_soft
                            } else {
                                palette.bg_surface
                            })
                            .border_1()
                            .border_color(if show_internal {
                                palette.accent.opacity(0.36)
                            } else {
                                palette.border_subtle
                            })
                            .text_size(palette.fonts.micro)
                            .text_color(if show_internal {
                                palette.accent
                            } else {
                                palette.text_muted
                            })
                            .on_click(move |_, _, cx| {
                                st_internal.update(cx, |s, cx| {
                                    s.store.blackboard_ui.show_internal_keys =
                                        !s.store.blackboard_ui.show_internal_keys;
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(LucideIcon::Eye)
                                    .size(palette.icon(11.5))
                                    .text_color(if show_internal {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                            )
                            .child(match locale {
                                Locale::EnUs => format!("Internal ({internal_count})"),
                                Locale::ZhCn => format!("内部键 ({internal_count})"),
                            }),
                    )
                }),
        )
        // Layer filter chips + Kind filter chips (inline when wide, two crisp lines when narrow)
        .child(if expanded_wide {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(layer_chips)
                .child(kind_chips)
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_1p5()
                .child(layer_chips)
                .child(kind_chips)
                .into_any_element()
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_entry_card(
    app_state: &Entity<AppState>,
    entry: &BlackboardEntry,
    ui: &BlackboardUiState,
    inputs: BlackboardInputs<'_>,
    now: chrono::DateTime<Utc>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let is_expanded = ui.expanded_key.as_deref() == Some(entry.key.as_str());
    let is_highlighted = ui.highlighted_key.as_deref() == Some(entry.key.as_str());
    let (layer_label, layer_fg, layer_bg) = layer_visual(entry.layer, palette);
    let (kind_label, kind_fg, kind_bg) = kind_visual(entry.kind, palette);
    let preview = format_blackboard_value_preview(&entry.value, 140);
    let age = format_relative_age(entry.updated_at, now, locale);

    let st_toggle = app_state.clone();
    let key_toggle = entry.key.clone();
    let st_edit = app_state.clone();
    let st_move = app_state.clone();
    let st_del = app_state.clone();

    let key_edit = entry.key.clone();
    let layer_edit = entry.layer;
    let kind_edit = entry.kind;
    let pretty_val = format_blackboard_value_pretty(&entry.value);
    let pretty_for_copy = pretty_val.clone();
    let pretty_for_edit = pretty_val.clone();
    let key_in_edit = inputs.key_input.clone();
    let val_in_edit = inputs.value_input.clone();

    let key_move = entry.key.clone();
    let next_layer = match entry.layer {
        BlackboardLayer::Core => BlackboardLayer::Archive,
        BlackboardLayer::Working | BlackboardLayer::Archive => BlackboardLayer::Core,
    };
    let move_label = match entry.layer {
        BlackboardLayer::Core => tr(locale, "Archive", "归档"),
        BlackboardLayer::Working | BlackboardLayer::Archive => {
            tr(locale, "Promote → Core", "升至 Core")
        }
    };
    let key_del = entry.key.clone();

    let is_archive = entry.layer == BlackboardLayer::Archive;
    let accent_bar_color = match entry.layer {
        BlackboardLayer::Core => palette.accent,
        BlackboardLayer::Working => palette.border,
        BlackboardLayer::Archive => palette.border_subtle,
    };

    h_flex()
        .id(ElementId::Name(format!("bb-entry-card-{}", entry.key).into()))
        .test_support()
        .w_full()
        .rounded_lg()
        .overflow_hidden()
        .bg(if is_highlighted {
            palette.accent_soft.opacity(0.45)
        } else {
            palette.bg_surface
        })
        .border_1()
        .border_color(if is_highlighted || is_expanded {
            palette.border_focus
        } else {
            palette.border_subtle
        })
        .when(is_archive && !is_expanded, |card| card.opacity(0.76))
        // Left vertical layer accent bar (3px)
        .child(div().w(px(3.0)).flex_shrink_0().bg(accent_bar_color))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .p_2p5()
                .gap_1p5()
                // Clickable summary header
                .child(
                    v_flex()
                        .id(ElementId::Name(format!("bb-entry-hdr-{}", entry.key).into()))
                        .cursor_pointer()
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .on_click(move |_, _, cx| {
                            st_toggle.update(cx, |s, cx| {
                                if s.store.blackboard_ui.expanded_key.as_deref()
                                    == Some(key_toggle.as_str())
                                {
                                    s.store.blackboard_ui.expanded_key = None;
                                } else {
                                    s.store.blackboard_ui.expanded_key = Some(key_toggle.clone());
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .justify_between()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(if is_expanded {
                                                LucideIcon::ChevronDown
                                            } else {
                                                LucideIcon::ChevronRight
                                            })
                                            .size(palette.icon(12.0))
                                            .text_color(palette.text_muted),
                                        )
                                        .child(render_soft_pill(
                                            kind_label,
                                            kind_bg,
                                            kind_fg,
                                            kind_fg.opacity(0.24),
                                            palette,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(entry.key.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1()
                                        .child(render_soft_pill(
                                            layer_label,
                                            layer_bg,
                                            layer_fg,
                                            palette.border_subtle,
                                            palette,
                                        ))
                                        .child(
                                            div()
                                                .font_family(palette.mono_font_family)
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(format!("v{}", entry.version)),
                                        ),
                                ),
                        )
                        .when(!is_expanded && !preview.is_empty(), |hdr| {
                            hdr.child(
                                div()
                                    .pl(px(16.0))
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .truncate()
                                    .child(preview),
                            )
                        })
                        .child(
                            h_flex()
                                .pl(px(16.0))
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(format!("{} · {age}", entry.author.as_str())),
                                ),
                        ),
                )
                // Expanded structured JSON detail + human intervention actions
                .when(is_expanded, |card| {
                    let is_json = !matches!(entry.value, serde_json::Value::String(_));
                    card.child(
                        v_flex()
                            .w_full()
                            .pt_1()
                            .gap_2()
                            .child(
                                div()
                                    .w_full()
                                    .p_2()
                                    .rounded_md()
                                    .bg(palette.bg_code)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .overflow_hidden()
                                    .child(render_selectable_code_body_compact(
                                        &format!("bb-json-{}", entry.key),
                                        if is_json { "json" } else { "" },
                                        &pretty_val,
                                        palette,
                                    )),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .justify_between()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                crate::ui::controls::QuietCopyButton::new(
                                                    format!("bb-copy-{}", entry.key),
                                                    tr(locale, "Copy", "复制"),
                                                    pretty_for_copy,
                                                    ControlTone::Ghost,
                                                    ControlSize::Compact,
                                                    palette,
                                                ),
                                            )
                                            .child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("bb-edit-{}", entry.key).into(),
                                                    ),
                                                    tr(locale, "Edit", "编辑"),
                                                    ControlTone::Ghost,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .icon(Icon::new(LucideIcon::SquarePen))
                                                .on_click(move |_, window, cx| {
                                                    key_in_edit.update(cx, |i, cx| {
                                                        i.set_value(key_edit.clone(), window, cx);
                                                    });
                                                    val_in_edit.update(cx, |i, cx| {
                                                        i.set_value(
                                                            pretty_for_edit.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                    st_edit.update(cx, |s, cx| {
                                                        s.store.blackboard_ui.composer_open = true;
                                                        s.store.blackboard_ui.editing_key =
                                                            Some(key_edit.clone());
                                                        s.store.blackboard_ui.draft_layer =
                                                            layer_edit;
                                                        s.store.blackboard_ui.draft_kind =
                                                            kind_edit;
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child(
                                                action_button(
                                                    ElementId::Name(
                                                        format!("bb-move-{}", entry.key).into(),
                                                    ),
                                                    move_label,
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .icon(Icon::new(LucideIcon::ArrowUp))
                                                .on_click(move |_, _, cx| {
                                                    st_move.update(cx, |s, cx| {
                                                        s.move_blackboard_entry_live(
                                                            &key_move, next_layer, cx,
                                                        );
                                                    });
                                                }),
                                            ),
                                    )
                                    .child(
                                        action_button(
                                            ElementId::Name(
                                                format!("bb-del-{}", entry.key).into(),
                                            ),
                                            tr(locale, "Delete", "删除"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Trash))
                                        .on_click({
                                            let pal = *palette;
                                            move |_, window, cx| {
                                                if window.has_active_dialog(cx) {
                                                    return;
                                                }
                                                let st_confirm = st_del.clone();
                                                let key_confirm = key_del.clone();
                                                window.open_alert_dialog(cx, move |dialog, _, cx| {
                                                    let loc =
                                                        st_confirm.read(cx).store.active_locale();
                                                    let st_do = st_confirm.clone();
                                                    let k_do = key_confirm.clone();
                                                    let title = match loc {
                                                        Locale::EnUs => {
                                                            format!("Delete \"{key_confirm}\"?")
                                                        }
                                                        Locale::ZhCn => {
                                                            format!("删除黑板条目「{key_confirm}」？")
                                                        }
                                                    };
                                                    let detail = tr(
                                                        loc,
                                                        "This removes the entry from the active Blackboard store.",
                                                        "此操作将从当前共享黑板存储中移除该条目。",
                                                    );
                                                    dialog
                                                        .title(title)
                                                        .entrance(DialogEntrance::None)
                                                        .centered()
                                                        .on_ok(|_, _, _| false)
                                                        .child(
                                                            div()
                                                                .text_size(pal.fonts.sm)
                                                                .text_color(pal.text_secondary)
                                                                .child(detail),
                                                        )
                                                        .footer(
                                                            h_flex()
                                                                .w_full()
                                                                .justify_end()
                                                                .gap_2()
                                                                .child(
                                                                    action_button(
                                                                        "bb-del-cancel",
                                                                        tr(loc, "Cancel", "取消"),
                                                                        ControlTone::Ghost,
                                                                        ControlSize::Default,
                                                                        &pal,
                                                                    )
                                                                    .on_click(|_, window, cx| {
                                                                        window.close_dialog(cx);
                                                                    }),
                                                                )
                                                                .child(
                                                                    action_button(
                                                                        "bb-del-confirm",
                                                                        tr(
                                                                            loc,
                                                                            "Delete entry",
                                                                            "删除条目",
                                                                        ),
                                                                        ControlTone::Danger,
                                                                        ControlSize::Default,
                                                                        &pal,
                                                                    )
                                                                    .on_click(
                                                                        move |_, window, cx| {
                                                                            st_do.update(
                                                                                cx,
                                                                                |s, cx| {
                                                                                    s.remove_blackboard_entry_live(
                                                                                        &k_do, cx,
                                                                                    );
                                                                                },
                                                                            );
                                                                            window.close_dialog(cx);
                                                                        },
                                                                    ),
                                                                ),
                                                        )
                                                });
                                            }
                                        }),
                                    ),
                            ),
                    )
                }),
        )
        .into_any_element()
}
