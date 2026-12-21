//! Inline metadata editor card embedded inside the Asset Detail Drawer.

use qioqio_assets::{AssetRecord, Sensitivity, StorageMode};

use super::super::*;

pub(super) fn render_asset_edit_form(
    app_state: &Entity<AppState>,
    asset: &AssetRecord,
    locale: Locale,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let is_secret = asset.sensitivity == Sensitivity::Secret;
    let is_inline = asset.storage_mode == StorageMode::Inline;
    let state_key = format!("{}:{}", asset.id, asset.updated_at);
    let title_init = asset.title.clone();
    let summary_init = asset.summary.clone();
    let tags_init = asset.tags.join(", ");
    let inline_init = asset.inline_text.clone().unwrap_or_default();

    let title_input = window.use_keyed_state(
        ElementId::Name(format!("assets-edit-title-{state_key}").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(title_init, window, cx);
            s
        },
    );
    let summary_input = window.use_keyed_state(
        ElementId::Name(format!("assets-edit-summary-{state_key}").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(summary_init, window, cx);
            s
        },
    );
    let tags_input = window.use_keyed_state(
        ElementId::Name(format!("assets-edit-tags-{state_key}").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(tags_init, window, cx);
            s
        },
    );
    let inline_input = is_inline.then(|| {
        window.use_keyed_state(
            ElementId::Name(format!("assets-edit-inline-{state_key}").into()),
            cx,
            |window, cx| {
                let mut s = InputState::new(window, cx);
                s.set_value(inline_init, window, cx);
                s
            },
        )
    });
    let mark_secret_state = window.use_keyed_state(
        ElementId::Name(format!("assets-edit-secret-{state_key}").into()),
        cx,
        |_, _| false,
    );
    let mark_secret = *mark_secret_state.read(cx);

    let st_save = app_state.clone();
    let st_cancel = app_state.clone();
    let save_scope = asset.scope;
    let save_id = asset.id.clone();
    let title_for_save = title_input.clone();
    let summary_for_save = summary_input.clone();
    let tags_for_save = tags_input.clone();
    let inline_for_save = inline_input.clone();
    let secret_toggle_state = mark_secret_state.clone();

    v_flex()
        .id("assets-drawer-edit-form")
        .w_full()
        .p_3()
        .gap_2p5()
        .rounded_lg()
        .bg(pal.bg_canvas)
        .border_1()
        .border_color(pal.accent.opacity(0.45))
        .child(
            div()
                .text_size(pal.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(pal.text_primary)
                .child(tr(locale, "Edit Asset", "编辑资产")),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "Title", "标题")),
                )
                .child(
                    div()
                        .id("assets-edit-title")
                        .w_full()
                        .child(with_input_edit_context_menu(
                            Input::new(&title_input),
                            &title_input,
                            app_state,
                        ))
                        .test_support(),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "Summary", "摘要")),
                )
                .child(
                    div()
                        .id("assets-edit-summary")
                        .w_full()
                        .child(with_input_edit_context_menu(
                            Input::new(&summary_input),
                            &summary_input,
                            app_state,
                        ))
                        .test_support(),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(tr(locale, "Tags (comma-separated)", "标签（用逗号分隔）")),
                )
                .child(
                    div()
                        .id("assets-edit-tags")
                        .w_full()
                        .child(with_input_edit_context_menu(
                            Input::new(&tags_input),
                            &tags_input,
                            app_state,
                        ))
                        .test_support(),
                ),
        )
        .when_some(inline_input, |col, inp| {
            col.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(tr(locale, "Content", "内联内容")),
                    )
                    .child(
                        div()
                            .id("assets-edit-inline")
                            .w_full()
                            .child(with_input_edit_context_menu(
                                Input::new(&inp),
                                &inp,
                                app_state,
                            ))
                            .test_support(),
                    ),
            )
        })
        .when(!is_secret, |col| {
            col.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(tr(
                                locale,
                                "Mark as Secret (locks to scope)",
                                "标记为机密（仅限当前作用域，不可撤销）",
                            )),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            action_button(
                                "assets-edit-secret-toggle",
                                if mark_secret {
                                    tr(locale, "Secret", "已标记机密")
                                } else {
                                    tr(locale, "Normal", "普通")
                                },
                                if mark_secret {
                                    ControlTone::Danger
                                } else {
                                    ControlTone::Secondary
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                secret_toggle_state.update(cx, |v, cx| {
                                    *v = !*v;
                                    cx.notify();
                                });
                            }),
                        ),
                    ),
            )
        })
        .child(
            h_flex()
                .w_full()
                .justify_end()
                .gap_1p5()
                .child(
                    action_button(
                        "assets-edit-cancel",
                        tr(locale, "Cancel", "取消"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.store.cancel_editing_asset();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "assets-edit-save",
                        tr(locale, "Save", "保存"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let title = title_for_save.read(cx).value().to_string();
                        let summary = summary_for_save.read(cx).value().to_string();
                        let tags_raw = tags_for_save.read(cx).value().to_string();
                        let tags: Vec<String> = tags_raw
                            .split([',', '，'])
                            .map(|s| s.trim().trim_start_matches('#').to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                        let inline_val = inline_for_save
                            .as_ref()
                            .map(|i| i.read(cx).value().to_string());
                        let id = save_id.clone();
                        st_save.update(cx, |s, cx| {
                            let _ = s.store.update_asset_metadata(
                                save_scope,
                                &id,
                                title,
                                summary,
                                tags,
                                inline_val,
                                mark_secret,
                            );
                            cx.notify();
                        });
                    }),
                ),
        )
        .test_support()
        .into_any_element()
}
