//! Unified wide centered Create / Edit Asset Modal (`assets-editor-modal`).
//!
//! Replaces cramped single-line inline forms with multiline `Textarea` summary & content editors,
//! dynamic `attrs_json` key/value row management, scope/kind/status selectors, and all-scope
//! one-way `Normal -> Secret` locking.

use std::collections::BTreeMap;

use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::{FontWeight, MouseButton};
use qioqio_assets::{AssetKind, AssetScope, Sensitivity};
use serde_json::Value;

use super::super::*;
use super::{kind_icon, kind_label, scope_label};
use crate::state::AssetEditorModalState;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, style_dialog_panel};
use crate::ui::motion;

fn parse_attr_value(raw: &str) -> Value {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if t.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if (!t.starts_with('0') || t == "0")
        && let Ok(n) = t.parse::<i64>()
    {
        return Value::from(n);
    }
    let looks_json = (t.starts_with('[') && t.ends_with(']'))
        || (t.starts_with('{') && t.ends_with('}'));
    if looks_json
        && let Ok(v) = serde_json::from_str::<Value>(t)
    {
        return v;
    }
    Value::String(t.to_owned())
}

pub fn render_asset_editor_modal(
    app_state: &Entity<AppState>,
    draft: &AssetEditorModalState,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let pal = *palette;
    let (locale, modal_error) = {
        let store = &app_state.read(cx).store;
        (store.active_locale(), store.assets.last_error.clone())
    };
    let is_editing = draft.editing.is_some();
    let key_prefix = format!(
        "assets-ed-{}-{}",
        draft.session_gen,
        draft
            .editing
            .as_ref()
            .map(|(_, id)| id.as_str())
            .unwrap_or("new")
    );

    let title_init = draft.title.clone();
    let summary_init = draft.summary.clone();
    let content_init = draft.inline_text.clone();
    let tags_init = draft.tags_csv.clone();

    let title_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-title").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Asset title (required)",
                "资产标题（必填）",
            ));
            s.set_value(title_init, window, cx);
            s
        },
    );
    let summary_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-summary").into()),
        cx,
        |window, cx| {
            let mut s = TextareaState::new(window, cx)
                .placeholder(tr(
                    locale,
                    "Optional concise Markdown summary…",
                    "可选：支持 Markdown 的精简摘要…",
                ))
                .rows(2);
            s.set_value(summary_init, window, cx);
            s
        },
    );
    let content_input = draft.is_inline_editable.then(|| {
        window.use_keyed_state(
            ElementId::Name(format!("{key_prefix}-content").into()),
            cx,
            |window, cx| {
                let mut s = TextareaState::new(window, cx)
                    .placeholder(tr(
                        locale,
                        "Multiline Markdown, code snippet, or structured notes…",
                        "支持多行 Markdown 笔记、代码片段或结构化说明…",
                    ))
                    .rows(6);
                s.set_value(content_init, window, cx);
                s
            },
        )
    });
    let tags_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-tags").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Comma-separated tags, e.g. prod, api, cert",
                "逗号分隔标签，例如：prod, api, cert",
            ));
            s.set_value(tags_init, window, cx);
            s
        },
    );
    let new_attr_key_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-ak").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(locale, "Key (e.g. type)", "属性名（如 type）"))
        },
    );
    let new_attr_val_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-av").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(locale, "Value", "属性值"))
        },
    );

    let chosen_scope = draft.scope;
    let chosen_kind = draft.kind;
    let chosen_status = draft.status.clone();
    let is_secret = draft.sensitivity == Sensitivity::Secret;
    let already_secret = draft.already_secret;
    let attr_rows: Vec<(usize, String, String)> = draft
        .attr_rows
        .iter()
        .enumerate()
        .filter(|(_, (k, v))| !k.trim().is_empty() || !v.trim().is_empty())
        .map(|(i, (k, v))| (i, k.clone(), v.clone()))
        .collect();

    let st_bg = app_state.clone();
    let st_cancel = app_state.clone();
    let st_close_x = app_state.clone();
    let st_submit = app_state.clone();
    let st_add_attr = app_state.clone();
    let st_secret = app_state.clone();
    let editing_pair = draft.editing.clone();

    let title_sub = title_input.clone();
    let summary_sub = summary_input.clone();
    let content_sub = content_input.clone();
    let tags_sub = tags_input.clone();
    let ak_add = new_attr_key_input.clone();
    let av_add = new_attr_val_input.clone();
    let ak_sub = new_attr_key_input.clone();
    let av_sub = new_attr_val_input.clone();

    let kind_choices: Vec<AssetKind> = if is_editing {
        vec![
            AssetKind::Entity,
            AssetKind::Note,
            AssetKind::Snippet,
            AssetKind::Document,
            AssetKind::File,
            AssetKind::Image,
        ]
    } else {
        vec![
            AssetKind::Entity,
            AssetKind::Note,
            AssetKind::Snippet,
            AssetKind::Document,
        ]
    };

    let status_choices: [(&str, &str); 3] = [
        ("active", tr(locale, "Active", "活跃")),
        ("archived", tr(locale, "Archived", "已归档")),
        ("obsolete", tr(locale, "Obsolete", "已废弃")),
    ];
    let can_submit = !title_input.read(cx).value().trim().is_empty();
    let vp = window.viewport_size();
    let modal_w = (vp.width - px(32.0)).min(px(640.0)).max(px(320.0));
    let modal_max_h = (vp.height - px(32.0)).min(px(690.0)).max(px(300.0));

    motion::animate_modal_backdrop(
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("assets-editor-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(pal.modal_scrim()),
            window,
            cx,
        )
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.close_asset_editor_modal();
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("assets-editor-modal")
                    .w(modal_w)
                    .max_h(modal_max_h)
                    .map(|surface| style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Header
                    .child(
                        h_flex()
                            .w_full()
                            .px_5()
                            .py_3p5()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .border_b_1()
                            .border_color(pal.border_subtle)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(kind_icon(chosen_kind))
                                            .size(pal.icon(16.0))
                                            .text_color(pal.accent),
                                    )
                                    .child(
                                        div()
                                            .text_size(pal.fonts.lg)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_primary)
                                            .child(if is_editing {
                                                tr(locale, "Edit asset", "编辑资产")
                                            } else {
                                                tr(locale, "New asset", "新建资产")
                                            }),
                                    ),
                            )
                            .child(
                                icon_button(
                                    "assets-editor-close",
                                    LucideIcon::X,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_close_x.update(cx, |s, cx| {
                                        s.store.close_asset_editor_modal();
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    // Scrollable Form Body
                    .child(
                        div()
                            .id("assets-editor-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .px_5()
                            .py_4()
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_3()
                                    // Row: Scope (create only) + Kind
                                    .when(!is_editing, |col| {
                                        col.child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .text_size(pal.fonts.micro)
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(pal.text_muted)
                                                        .child(tr(locale, "Target Scope", "写入作用域")),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .children(
                                                            [
                                                                AssetScope::Project,
                                                                AssetScope::Session,
                                                                AssetScope::Global,
                                                            ]
                                                            .into_iter()
                                                            .map(|sc| {
                                                                let st_sc = app_state.clone();
                                                                let available = app_state
                                                                    .read(cx)
                                                                    .store
                                                                    .resolved_asset_dir(sc)
                                                                    .is_some();
                                                                action_button(
                                                                    ElementId::Name(
                                                                        format!(
                                                                            "assets-ed-scope-{}",
                                                                            sc.as_str()
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                    scope_label(sc, locale),
                                                                    ControlTone::Ghost,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .selected(chosen_scope == sc)
                                                                .disabled(!available)
                                                                .on_click(move |_, _, cx| {
                                                                    st_sc.update(cx, |s, cx| {
                                                                        if let Some(m) = s
                                                                            .store
                                                                            .assets
                                                                            .editor_modal
                                                                            .as_mut()
                                                                        {
                                                                            m.scope = sc;
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                })
                                                            }),
                                                        ),
                                                ),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_muted)
                                                    .child(tr(locale, "Type", "资产类型")),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .flex_wrap()
                                                    .children(kind_choices.into_iter().map(|k| {
                                                        let st_k = app_state.clone();
                                                        action_button(
                                                            ElementId::Name(
                                                                format!(
                                                                    "assets-ed-kind-{}",
                                                                    k.as_str()
                                                                )
                                                                .into(),
                                                            ),
                                                            kind_label(k, locale),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .selected(chosen_kind == k)
                                                        .icon(Icon::new(kind_icon(k)))
                                                        .on_click(move |_, _, cx| {
                                                            st_k.update(cx, |s, cx| {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .assets
                                                                    .editor_modal
                                                                    .as_mut()
                                                                {
                                                                    m.kind = k;
                                                                }
                                                                cx.notify();
                                                            });
                                                        })
                                                    })),
                                            ),
                                    )
                                    // Title
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_muted)
                                                    .child(tr(locale, "Title *", "标题 *")),
                                            )
                                            .child(
                                                div()
                                                    .id("assets-editor-title")
                                                    .w_full()
                                                    .child(with_input_edit_context_menu(
                                                        Input::new(&title_input),
                                                        &title_input,
                                                        app_state,
                                                    ))
                                                    .test_support(),
                                            ),
                                    )
                                    // Multiline Summary Textarea
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_muted)
                                                    .child(tr(locale, "Summary (Markdown)", "摘要（支持 Markdown）")),
                                            )
                                            .child(
                                                div()
                                                    .id("assets-editor-summary")
                                                    .w_full()
                                                    .child(Textarea::new(&summary_input))
                                                    .test_support(),
                                            ),
                                    )
                                    // Multiline Content Textarea (for inline assets)
                                    .when_some(content_input, |col, inp| {
                                        col.child(
                                            v_flex()
                                                .w_full()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_size(pal.fonts.micro)
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(pal.text_muted)
                                                        .child(tr(
                                                            locale,
                                                            "Content (Multiline)",
                                                            "正文 / 代码 / 说明（支持多行）",
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("assets-editor-content")
                                                        .w_full()
                                                        .when(chosen_kind == AssetKind::Snippet, |d| {
                                                            d.font_family(pal.mono_font_family)
                                                        })
                                                        .child(Textarea::new(&inp))
                                                        .test_support(),
                                                ),
                                        )
                                    })
                                    // Tags
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_muted)
                                                    .child(tr(
                                                        locale,
                                                        "Tags (comma-separated)",
                                                        "标签（逗号分隔）",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id("assets-editor-tags")
                                                    .w_full()
                                                    .child(with_input_edit_context_menu(
                                                        Input::new(&tags_input),
                                                        &tags_input,
                                                        app_state,
                                                    ))
                                                    .test_support(),
                                            ),
                                    )
                                    // Structured Attributes (attrs_json) KV editor
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .p_2p5()
                                            .gap_2()
                                            .rounded_lg()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_secondary)
                                                    .child(tr(
                                                        locale,
                                                        "Structured Attributes (attrs_json)",
                                                        "结构化属性（键值对，支持 type 子分类与表格列展示）",
                                                    )),
                                            )
                                            .children(attr_rows.into_iter().map(|(idx, k, v)| {
                                                let st_rm = app_state.clone();
                                                h_flex()
                                                    .id(("assets-ed-attr-row", idx))
                                                    .w_full()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .px_2()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(pal.bg_surface)
                                                    .border_1()
                                                    .border_color(pal.border_subtle)
                                                    .child(
                                                        div()
                                                            .w(px(140.0))
                                                            .flex_shrink_0()
                                                            .truncate()
                                                            .font_family(pal.mono_font_family)
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.accent)
                                                            .child(k),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .font_family(pal.mono_font_family)
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.text_primary)
                                                            .child(v),
                                                    )
                                                    .child(
                                                        icon_button(
                                                            ElementId::Name(
                                                                format!("assets-ed-attr-del-{idx}")
                                                                    .into(),
                                                            ),
                                                            LucideIcon::X,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_rm.update(cx, |s, cx| {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .assets
                                                                    .editor_modal
                                                                    .as_mut()
                                                                    && idx < m.attr_rows.len()
                                                                {
                                                                    m.attr_rows.remove(idx);
                                                                }
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                            }))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .id("assets-editor-attr-key")
                                                            .w(px(150.0))
                                                            .flex_shrink_0()
                                                            .child(Input::new(&new_attr_key_input))
                                                            .test_support(),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("assets-editor-attr-val")
                                                            .flex_1()
                                                            .min_w_0()
                                                            .child(Input::new(&new_attr_val_input))
                                                            .test_support(),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "assets-editor-attr-add",
                                                            tr(locale, "+ Add", "+ 添加"),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            let k = ak_add
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            let v = av_add
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            if k.is_empty() {
                                                                return;
                                                            }
                                                            st_add_attr.update(cx, |s, cx| {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .assets
                                                                    .editor_modal
                                                                    .as_mut()
                                                                {
                                                                    if let Some(existing) = m
                                                                        .attr_rows
                                                                        .iter_mut()
                                                                        .find(|(ek, _)| ek == &k)
                                                                    {
                                                                        existing.1 = v;
                                                                    } else {
                                                                        m.attr_rows.push((k, v));
                                                                    }
                                                                }
                                                                cx.notify();
                                                            });
                                                            ak_add.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                            av_add.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                        }),
                                                    ),
                                            ),
                                    )
                                    // Status & Sensitivity row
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
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.text_muted)
                                                            .child(tr(locale, "Status:", "状态：")),
                                                    )
                                                    .children(status_choices.into_iter().map(
                                                        |(st_val, label)| {
                                                            let active = chosen_status
                                                                .eq_ignore_ascii_case(st_val);
                                                            let st_s = app_state.clone();
                                                            let val_owned = st_val.to_owned();
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!(
                                                                        "assets-ed-status-{st_val}"
                                                                    )
                                                                    .into(),
                                                                ),
                                                                label,
                                                                ControlTone::Ghost,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .selected(active)
                                                            .on_click(move |_, _, cx| {
                                                                let v = val_owned.clone();
                                                                st_s.update(cx, |s, cx| {
                                                                    if let Some(m) = s
                                                                        .store
                                                                        .assets
                                                                        .editor_modal
                                                                        .as_mut()
                                                                    {
                                                                        m.status = v;
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                        },
                                                    )),
                                            )
                                            .child(
                                                action_button(
                                                    "assets-editor-secret-toggle",
                                                    if is_secret {
                                                        tr(locale, "Secret (Locked to scope)", "机密（仅限当前层）")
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
                                                .disabled(already_secret)
                                                .tooltip(if already_secret {
                                                    tr(
                                                        locale,
                                                        "Secret sensitivity is permanent and cannot be downgraded",
                                                        "机密标记不可撤销，禁止降级或跨层晋升",
                                                    )
                                                } else {
                                                    tr(
                                                        locale,
                                                        "Lock this asset to its current scope (blocks cross-scope promotion & default export)",
                                                        "标记为机密资产（禁止跨层晋升与默认导出）",
                                                    )
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_secret.update(cx, |s, cx| {
                                                        if let Some(m) =
                                                            s.store.assets.editor_modal.as_mut()
                                                            && !m.already_secret
                                                        {
                                                            m.sensitivity =
                                                                if m.sensitivity == Sensitivity::Secret {
                                                                    Sensitivity::Normal
                                                                } else {
                                                                    Sensitivity::Secret
                                                                };
                                                        }
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    ),
                            ),
                    )
                    .when_some(modal_error, |card, err| {
                        card.child(
                            div()
                                .id("assets-editor-error")
                                .mx_5()
                                .mb_2()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(pal.danger_soft)
                                .border_1()
                                .border_color(pal.danger.opacity(0.32))
                                .text_size(pal.fonts.xs)
                                .text_color(pal.danger)
                                .child(err),
                        )
                    })
                    // Footer
                    .child(
                        h_flex()
                            .w_full()
                            .px_5()
                            .py_3()
                            .gap_2()
                            .justify_end()
                            .bg(pal.bg_surface_elevated)
                            .rounded_bl(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                            .rounded_br(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                            .border_t_1()
                            .border_color(pal.border_subtle)
                            .child(
                                action_button(
                                    "assets-editor-cancel",
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.close_asset_editor_modal();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "assets-editor-submit",
                                    if is_editing {
                                        tr(locale, "Save changes", "保存修改")
                                    } else {
                                        tr(locale, "Create asset", "创建资产")
                                    },
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .disabled(!can_submit)
                                .on_click(move |_, _, cx| {
                                    let title = title_sub.read(cx).value().to_string();
                                    let summary = summary_sub.read(cx).value().to_string();
                                    let inline_opt = content_sub
                                        .as_ref()
                                        .map(|i| i.read(cx).value().to_string());
                                    let tags_raw = tags_sub.read(cx).value().to_string();
                                    let tags: Vec<String> = tags_raw
                                        .split([',', '，'])
                                        .map(|s| s.trim().trim_start_matches('#').to_owned())
                                        .filter(|s| !s.is_empty())
                                        .collect();
                                    let pending_k = ak_sub.read(cx).value().trim().to_owned();
                                    let pending_v = av_sub.read(cx).value().trim().to_owned();
                                    let edit_target = editing_pair.clone();

                                    st_submit.update(cx, |s, cx| {
                                        let Some(m) = s.store.assets.editor_modal.clone() else {
                                            return;
                                        };
                                        let mut attrs: BTreeMap<String, Value> = BTreeMap::new();
                                        for (k, v) in &m.attr_rows {
                                            let kt = k.trim();
                                            if !kt.is_empty() {
                                                attrs.insert(kt.to_owned(), parse_attr_value(v));
                                            }
                                        }
                                        if !pending_k.is_empty() {
                                            attrs.insert(pending_k, parse_attr_value(&pending_v));
                                        }
                                        if let Some((sc, id)) = edit_target {
                                            let mark_secret =
                                                !m.already_secret && m.sensitivity == Sensitivity::Secret;
                                            let _ = s.store.update_asset_full(
                                                sc,
                                                &id,
                                                Some(m.kind),
                                                title,
                                                summary,
                                                tags,
                                                inline_opt,
                                                Some(attrs),
                                                Some(m.status),
                                                mark_secret,
                                            );
                                        } else {
                                            let _ = s.store.create_asset_full(
                                                m.scope,
                                                m.kind,
                                                title,
                                                summary,
                                                inline_opt.unwrap_or_default(),
                                                tags,
                                                attrs,
                                                m.status,
                                                m.sensitivity,
                                            );
                                        }
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .test_support(),
                "anim-assets-editor-modal",
            )),
        "anim-assets-editor-backdrop",
    )
}
