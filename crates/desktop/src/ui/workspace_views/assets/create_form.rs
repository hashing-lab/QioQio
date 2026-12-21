//! Compact inline asset creator panel embedded at the top of `PrimaryMode::Assets`.
//!
//! Lets users create structured `Entity`, `Note`, `Snippet`, or `Document` assets
//! directly in the active scope without switching to the CLI.

use qioqio_assets::{AssetKind, AssetScope, Sensitivity};

use super::super::*;
use super::{kind_icon, kind_label};

pub(super) fn render_asset_create_form(
    app_state: &Entity<AppState>,
    active_scope: AssetScope,
    locale: Locale,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;

    let kind_state = window.use_keyed_state("assets-create-kind", cx, |_, _| AssetKind::Entity);
    let secret_state = window.use_keyed_state("assets-create-secret", cx, |_, _| false);
    let title_input = window.use_keyed_state("assets-create-title-inp", cx, InputState::new);
    let summary_input = window.use_keyed_state("assets-create-summary-inp", cx, InputState::new);
    let content_input = window.use_keyed_state("assets-create-content-inp", cx, InputState::new);
    let tags_input = window.use_keyed_state("assets-create-tags-inp", cx, InputState::new);

    let chosen_kind = *kind_state.read(cx);
    let is_secret = *secret_state.read(cx);

    let st_cancel = app_state.clone();
    let st_submit = app_state.clone();
    let secret_toggle = secret_state.clone();
    let title_sub = title_input.clone();
    let summary_sub = summary_input.clone();
    let content_sub = content_input.clone();
    let tags_sub = tags_input.clone();
    let secret_sub = secret_state;

    v_flex()
        .id("assets-create-form")
        .mx_5()
        .mt_3()
        .p_3()
        .gap_2p5()
        .rounded_lg()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.accent.opacity(0.45))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(locale, "New Inline Asset", "新建内联资产")),
                        )
                        .children(
                            [
                                (AssetKind::Entity, "assets-create-kind-entity"),
                                (AssetKind::Note, "assets-create-kind-note"),
                                (AssetKind::Snippet, "assets-create-kind-snippet"),
                                (AssetKind::Document, "assets-create-kind-document"),
                            ]
                            .into_iter()
                            .map(|(k, id)| {
                                let ks = kind_state.clone();
                                action_button(
                                    id,
                                    kind_label(k, locale),
                                    if chosen_kind == k {
                                        ControlTone::Primary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(kind_icon(k)))
                                .on_click(move |_, _, cx| {
                                    ks.update(cx, |v, cx| {
                                        *v = k;
                                        cx.notify();
                                    });
                                })
                            }),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .when(active_scope == AssetScope::Session, |row| {
                            row.child(
                                action_button(
                                    "assets-create-secret-toggle",
                                    if is_secret {
                                        tr(locale, "Secret (Session-only)", "机密（仅限会话）")
                                    } else {
                                        tr(locale, "Normal", "普通")
                                    },
                                    if is_secret {
                                        ControlTone::Danger
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(if is_secret {
                                    LucideIcon::Lock
                                } else {
                                    LucideIcon::Globe
                                }))
                                .on_click(move |_, _, cx| {
                                    secret_toggle.update(cx, |v, cx| {
                                        *v = !*v;
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "assets-create-cancel",
                                tr(locale, "Cancel", "取消"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.assets.creating_asset_open = false;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "assets-create-submit",
                                tr(locale, "Create", "创建"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                let title = title_sub.read(cx).value().to_string();
                                let summary = summary_sub.read(cx).value().to_string();
                                let content = content_sub.read(cx).value().to_string();
                                let tags_raw = tags_sub.read(cx).value().to_string();
                                let tags: Vec<String> = tags_raw
                                    .split([',', '，'])
                                    .map(|s| s.trim().trim_start_matches('#').to_owned())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                let sens = if active_scope == AssetScope::Session
                                    && *secret_sub.read(cx)
                                {
                                    Sensitivity::Secret
                                } else {
                                    Sensitivity::Normal
                                };
                                let ok = st_submit.update(cx, |s, cx| {
                                    let res = s.store.create_inline_asset(
                                        chosen_kind,
                                        title,
                                        summary,
                                        content,
                                        tags,
                                        sens,
                                    );
                                    cx.notify();
                                    res.is_ok()
                                });
                                if ok {
                                    title_sub.update(cx, |i, cx| i.set_value("", window, cx));
                                    summary_sub.update(cx, |i, cx| i.set_value("", window, cx));
                                    content_sub.update(cx, |i, cx| i.set_value("", window, cx));
                                    tags_sub.update(cx, |i, cx| i.set_value("", window, cx));
                                    secret_sub.update(cx, |v, _| *v = false);
                                }
                            }),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .flex_wrap()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(180.0))
                        .gap_1()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(locale, "Title *", "标题 *")),
                        )
                        .child(
                            div()
                                .id("assets-create-title")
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
                        .flex_1()
                        .min_w(px(180.0))
                        .gap_1()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(locale, "Summary", "摘要")),
                        )
                        .child(
                            div()
                                .id("assets-create-summary")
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
                        .flex_1()
                        .min_w(px(180.0))
                        .gap_1()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(locale, "Content", "内容 / 地址 / 代码")),
                        )
                        .child(
                            div()
                                .id("assets-create-content")
                                .w_full()
                                .child(with_input_edit_context_menu(
                                    Input::new(&content_input),
                                    &content_input,
                                    app_state,
                                ))
                                .test_support(),
                        ),
                )
                .child(
                    v_flex()
                        .w(px(180.0))
                        .gap_1()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(tr(locale, "Tags (comma-separated)", "标签（逗号分隔）")),
                        )
                        .child(
                            div()
                                .id("assets-create-tags")
                                .w_full()
                                .child(with_input_edit_context_menu(
                                    Input::new(&tags_input),
                                    &tags_input,
                                    app_state,
                                ))
                                .test_support(),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}
