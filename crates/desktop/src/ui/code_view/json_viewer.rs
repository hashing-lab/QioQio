//! Dual-mode beautified JSON Viewer (`Code | Tree`) and Smart Auto-JSON Payload Card.
//!
//! Decoupled from any single feature module via `JsonViewerAction` dispatch so Call Trace,
//! Gateway capture inspectors, Developer Panel, and future views can reuse it directly.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use serde_json::Value;

use crate::domain::{JsonViewMode, bounded_pretty_json};
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;

use super::code_block::{render_selectable_code_body, render_selectable_code_body_compact};
use super::json_tree::{render_json_tree, try_parse_json_structure};

const CODE_PREVIEW_CHAR_CAP: usize = 24_000;

/// Actions emitted by interactive controls inside `JsonViewer` / `SmartPayloadCard`.
#[derive(Clone, Debug)]
pub enum JsonViewerAction {
    SetMode(JsonViewMode),
    ToggleCompact,
    TogglePath(String),
    SetExpandAll { card_id: String, expand: bool },
    ToggleString(String),
    ToggleSmartRaw(String),
    NotifyCopied {
        title: &'static str,
        detail: Option<String>,
    },
}

pub type JsonViewerDispatch = Arc<dyn Fn(JsonViewerAction, &mut App) + Send + Sync>;

/// Read-only projection of viewer interaction state passed into `render_json_card`.
#[derive(Clone, Copy)]
pub struct JsonViewerStateRef<'a> {
    pub mode: JsonViewMode,
    pub compact: bool,
    pub toggled_paths: &'a HashSet<String>,
    pub expand_overrides: &'a HashMap<String, bool>,
    pub expanded_strings: &'a HashSet<String>,
    pub smart_raw_cards: &'a HashSet<String>,
}

/// Renders a full-featured JSON card with `Code | Tree` toggle, `Pretty | Compact` (in Code mode),
/// `Expand | Collapse` (in Tree mode), size/key metrics, and one-click full copy.
#[allow(clippy::too_many_arguments)]
pub fn render_json_card(
    card_id: &str,
    title: &str,
    raw_json: &str,
    parsed_hint: Option<&Value>,
    auto_detected: bool,
    show_raw_toggle: bool,
    accent_left: bool,
    state: JsonViewerStateRef<'_>,
    dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let ct = pal.code_theme;
    let header_muted = ct.fg.opacity(if ct.is_dark { 0.68 } else { 0.62 });
    let parsed_owned = if parsed_hint.is_none() {
        serde_json::from_str::<Value>(raw_json).ok()
    } else {
        None
    };
    let parsed_val: Option<&Value> = parsed_hint.or(parsed_owned.as_ref());

    let effective_mode = match (parsed_val.is_some(), state.mode) {
        (true, JsonViewMode::Tree) => JsonViewMode::Tree,
        _ => JsonViewMode::Code,
    };

    let full_pretty = parsed_val
        .and_then(|v| serde_json::to_string_pretty(v).ok())
        .unwrap_or_else(|| raw_json.to_owned());

    let (code_display, truncated) = if state.compact {
        let compact_str = parsed_val
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_else(|| raw_json.to_owned());
        let count = compact_str.chars().count();
        if count > CODE_PREVIEW_CHAR_CAP {
            let prefix: String = compact_str.chars().take(CODE_PREVIEW_CHAR_CAP).collect();
            (format!("{prefix}\n…"), true)
        } else {
            (compact_str, false)
        }
    } else {
        bounded_pretty_json(raw_json, CODE_PREVIEW_CHAR_CAP)
    };

    let size_meta = format_json_meta(raw_json.len(), parsed_val);
    let badge_text = if auto_detected { "JSON · auto" } else { "JSON" };

    // Segmented mode switcher: Code | Tree
    let mode_switcher = parsed_val.is_some().then(|| {
        h_flex()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded_md()
            .bg(ct.bg)
            .border_1()
            .border_color(ct.border)
            .children(JsonViewMode::ALL.into_iter().map(|m| {
                let active = effective_mode == m;
                let d = dispatch.clone();
                div()
                    .id(ElementId::Name(
                        format!("jv-mode-{card_id}-{:?}", m).into(),
                    ))
                    .cursor_pointer()
                    .px_2()
                    .py(px(1.5))
                    .rounded_sm()
                    .bg(if active {
                        pal.accent_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_size(pal.fonts.micro)
                    .font_weight(if active {
                        gpui_kit::FontWeight::SEMIBOLD
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(if active { pal.accent } else { header_muted })
                    .hover(|s| if active { s } else { s.text_color(ct.fg) })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        (d)(JsonViewerAction::SetMode(m), cx);
                    })
                    .child(m.label_for(locale))
                    .test_support()
            }))
    });

    // Contextual secondary control (Pretty/Compact in Code mode, Expand/Collapse in Tree mode)
    let contextual_controls: AnyElement = match effective_mode {
        JsonViewMode::Code | JsonViewMode::Dialogue => {
            let d = dispatch.clone();
            div()
                .id(ElementId::Name(format!("jv-compact-{card_id}").into()))
                .cursor_pointer()
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .text_size(pal.fonts.micro)
                .text_color(header_muted)
                .hover(|s| s.bg(ct.fg.opacity(0.08)).text_color(ct.fg))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    (d)(JsonViewerAction::ToggleCompact, cx);
                })
                .child(if state.compact {
                    tr(locale, "Pretty", "格式化")
                } else {
                    tr(locale, "Compact", "压缩")
                })
                .test_support()
                .into_any_element()
        }
        JsonViewMode::Tree => {
            let d_exp = dispatch.clone();
            let d_col = dispatch.clone();
            let cid_exp = card_id.to_owned();
            let cid_col = card_id.to_owned();
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id(ElementId::Name(format!("jv-expand-{card_id}").into()))
                        .cursor_pointer()
                        .px_1p5()
                        .py(px(2.0))
                        .rounded_md()
                        .text_size(pal.fonts.micro)
                        .text_color(header_muted)
                        .hover(|s| s.bg(ct.fg.opacity(0.08)).text_color(ct.fg))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            (d_exp)(
                                JsonViewerAction::SetExpandAll {
                                    card_id: cid_exp.clone(),
                                    expand: true,
                                },
                                cx,
                            );
                        })
                        .child(tr(locale, "Expand", "展开"))
                        .test_support(),
                )
                .child(
                    div()
                        .id(ElementId::Name(format!("jv-collapse-{card_id}").into()))
                        .cursor_pointer()
                        .px_1p5()
                        .py(px(2.0))
                        .rounded_md()
                        .text_size(pal.fonts.micro)
                        .text_color(header_muted)
                        .hover(|s| s.bg(ct.fg.opacity(0.08)).text_color(ct.fg))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            (d_col)(
                                JsonViewerAction::SetExpandAll {
                                    card_id: cid_col.clone(),
                                    expand: false,
                                },
                                cx,
                            );
                        })
                        .child(tr(locale, "Collapse", "收起"))
                        .test_support(),
                )
                .into_any_element()
        }
    };

    let raw_toggle_btn = show_raw_toggle.then(|| {
        let d = dispatch.clone();
        let cid = card_id.to_owned();
        div()
            .id(ElementId::Name(format!("jv-raw-toggle-{card_id}").into()))
            .cursor_pointer()
            .px_1p5()
            .py(px(2.0))
            .rounded_md()
            .text_size(pal.fonts.micro)
            .text_color(header_muted)
            .hover(|s| s.bg(ct.fg.opacity(0.08)).text_color(ct.fg))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                (d)(JsonViewerAction::ToggleSmartRaw(cid.clone()), cx);
            })
            .child(tr(locale, "Raw", "原文"))
            .test_support()
    });

    let d_copy = dispatch.clone();
    let copy_btn = h_flex()
        .id(ElementId::Name(format!("jv-copy-{card_id}").into()))
        .cursor_pointer()
        .h(px(22.0))
        .px_2()
        .gap_1()
        .items_center()
        .rounded_md()
        .hover(|s| s.bg(ct.fg.opacity(0.08)))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(full_pretty.clone()));
            (d_copy)(
                JsonViewerAction::NotifyCopied {
                    title: tr(locale, "Copied JSON", "已复制 JSON"),
                    detail: None,
                },
                cx,
            );
        })
        .child(
            Icon::new(LucideIcon::Copy)
                .size(pal.icon(11.5))
                .text_color(header_muted),
        )
        .child(
            crate::ui::controls::inline_label(tr(locale, "Copy", "复制"), pal.fonts.micro, pal)
                .text_color(header_muted),
        )
        .test_support();

    let body: AnyElement = match (effective_mode, parsed_val) {
        (JsonViewMode::Tree, Some(val)) => render_json_tree(
            card_id,
            val,
            state.expand_overrides.get(card_id).copied(),
            state.toggled_paths,
            state.expanded_strings,
            &dispatch,
            locale,
            pal,
        ),
        _ => {
            let show_gutter = !state.compact && code_display.lines().count() > 1;
            let code_el = if show_gutter {
                render_selectable_code_body(card_id, "json", &code_display, pal)
            } else {
                render_selectable_code_body_compact(card_id, "json", &code_display, pal)
            };
            let d_switch_tree = dispatch.clone();
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(code_el)
                .when(truncated, |col| {
                    col.child(
                        h_flex()
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .rounded_md()
                            .bg(ct.header_bg)
                            .border_1()
                            .border_color(ct.border)
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(ct.line_number)
                                    .child(tr(
                                        locale,
                                        "Code preview capped at 24K chars: switch to Tree to browse the full structure, or copy.",
                                        "代码预览已限制 24K 字符：切换到「树形」可无截断浏览完整结构，或点击复制获取全文。",
                                    )),
                            )
                            .when(parsed_val.is_some(), |row| {
                                row.child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("jv-trunc-tree-{card_id}").into(),
                                        ))
                                        .flex_shrink_0()
                                        .cursor_pointer()
                                        .px_2()
                                        .py(px(1.5))
                                        .rounded_sm()
                                        .bg(pal.accent_soft)
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.accent)
                                        .on_click(move |_, _, cx| {
                                            (d_switch_tree)(
                                                JsonViewerAction::SetMode(JsonViewMode::Tree),
                                                cx,
                                            );
                                        })
                                        .child(tr(locale, "Switch to tree", "切换树形"))
                                        .test_support(),
                                )
                            }),
                    )
                })
                .into_any_element()
        }
    };

    v_flex()
        .id(ElementId::Name(format!("jv-card-{card_id}").into()))
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .when(accent_left, |el| el.border_l_2().border_color(pal.accent))
        .overflow_hidden()
        .child(
            h_flex()
                .min_h(px(34.0))
                .px_3()
                .py_1()
                .gap_2()
                .flex_wrap()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .rounded_tl(px(11.0))
                .rounded_tr(px(11.0))
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(ct.fg)
                                .truncate()
                                .child(title.to_owned()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(pal.accent_soft)
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(pal.accent)
                                .child(badge_text),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(header_muted)
                                .child(size_meta),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when_some(mode_switcher, gpui_kit::ParentElement::child)
                        .child(contextual_controls)
                        .when_some(raw_toggle_btn, gpui_kit::ParentElement::child)
                        .child(copy_btn),
                ),
        )
        .child(
            v_flex()
                .id(ElementId::Name(format!("jv-body-{card_id}").into()))
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(body)
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

/// Smart payload card that auto-detects valid JSON Objects/Arrays (e.g., tool outputs,
/// ACP payloads, `Role::Tool` messages) and renders them via `JsonViewer` with a `Raw` toggle,
/// while rendering non-JSON text cleanly with `CodeThemePalette` and selectable text.
#[allow(clippy::too_many_arguments)]
pub fn render_smart_payload_card(
    card_id: &str,
    title: &str,
    content: &str,
    fallback_language: &str,
    accent_left: bool,
    state: JsonViewerStateRef<'_>,
    dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let parsed = try_parse_json_structure(content);
    let forced_raw = state.smart_raw_cards.contains(card_id);

    if let Some(ref val) = parsed
        && !forced_raw
    {
        return render_json_card(
            card_id,
            title,
            content,
            Some(val),
            true,
            true,
            accent_left,
            state,
            dispatch,
            locale,
            pal,
        );
    }

    let ct = pal.code_theme;
    let header_muted = ct.fg.opacity(if ct.is_dark { 0.68 } else { 0.62 });
    let detected_lang = detect_text_language(content, fallback_language);
    let copy_val = content.to_owned();
    let d_copy = dispatch.clone();
    let d_json = dispatch.clone();
    let cid_json = card_id.to_owned();

    v_flex()
        .id(ElementId::Name(format!("sp-card-{card_id}").into()))
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(ct.bg)
        .border_1()
        .border_color(ct.border)
        .when(accent_left, |el| el.border_l_2().border_color(pal.accent))
        .overflow_hidden()
        .child(
            h_flex()
                .min_h(px(32.0))
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(ct.header_bg)
                .rounded_tl(px(11.0))
                .rounded_tr(px(11.0))
                .border_b_1()
                .border_color(ct.border)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(ct.fg)
                                .truncate()
                                .child(title.to_owned()),
                        )
                        .when(!detected_lang.is_empty() && detected_lang != "text", |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(ct.fg.opacity(if ct.is_dark { 0.08 } else { 0.06 }))
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(header_muted)
                                    .child(crate::infra::syntax::LanguageRegistry::display_name(
                                        detected_lang,
                                    )),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when(parsed.is_some(), |row| {
                            row.child(
                                div()
                                    .id(ElementId::Name(format!("sp-as-json-{card_id}").into()))
                                    .cursor_pointer()
                                    .px_1p5()
                                    .py(px(2.0))
                                    .rounded_md()
                                    .bg(pal.accent_soft)
                                    .text_size(pal.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(pal.accent)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        (d_json)(
                                            JsonViewerAction::ToggleSmartRaw(cid_json.clone()),
                                            cx,
                                        );
                                    })
                                    .child("JSON")
                                    .test_support(),
                            )
                        })
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("sp-copy-{card_id}").into()))
                                .cursor_pointer()
                                .h(px(22.0))
                                .px_2()
                                .gap_1()
                                .items_center()
                                .rounded_md()
                                .hover(|s| s.bg(ct.fg.opacity(0.08)))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_val.clone(),
                                    ));
                                    (d_copy)(
                                        JsonViewerAction::NotifyCopied {
                                            title: tr(
                                                locale,
                                                "Copied to clipboard",
                                                "已复制到剪贴板",
                                            ),
                                            detail: None,
                                        },
                                        cx,
                                    );
                                })
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(pal.icon(11.5))
                                        .text_color(header_muted),
                                )
                                .child(
                                    crate::ui::controls::inline_label(
                                        tr(locale, "Copy", "复制"),
                                        pal.fonts.micro,
                                        pal,
                                    )
                                    .text_color(header_muted),
                                )
                                .test_support(),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .px_3p5()
                .py_3()
                .child(render_selectable_code_body_compact(
                    card_id,
                    detected_lang,
                    content,
                    pal,
                )),
        )
        .test_support()
        .into_any_element()
}

fn format_json_meta(byte_len: usize, val: Option<&Value>) -> String {
    let size = if byte_len >= 1024 * 1024 {
        format!("{:.1} MB", byte_len as f64 / (1024.0 * 1024.0))
    } else if byte_len >= 1024 {
        format!("{:.1} KB", byte_len as f64 / 1024.0)
    } else {
        format!("{byte_len} B")
    };
    match val {
        Some(Value::Object(m)) => format!("{size} · {} keys", m.len()),
        Some(Value::Array(a)) => format!("{size} · {} items", a.len()),
        _ => size,
    }
}

fn detect_text_language<'a>(content: &str, fallback: &'a str) -> &'a str {
    let trimmed = content.trim_start();
    if trimmed.starts_with("diff --git ")
        || (trimmed.starts_with("--- ") && content.contains("\n+++ "))
    {
        return "diff";
    }
    if trimmed.starts_with("HTTP/1.") || trimmed.starts_with("HTTP/2") {
        return "http";
    }
    fallback
}
