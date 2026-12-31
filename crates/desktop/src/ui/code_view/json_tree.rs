//! Interactive collapsible JSON Tree renderer backed by `CodeThemePalette`.
//!
//! Features:
//! - Lazy subtree rendering (only expanded branches materialize, so 200KB+ LLM JSON payloads
//!   browse smoothly with zero truncation).
//! - Indent guides (`code_theme.indent_guide`) and depth-colored brackets (`bracket_color`).
//! - Collapsed inline previews (`{ model: "claude-...", messages: [8], ... }`).
//! - Multi-line / long string unescaping toggle (read embedded prompts without `\n` soup).
//! - Per-node hover actions: Copy JSONPath (`$.request.messages[1].content`) & Copy Value.

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
    relative,
};
use serde_json::Value;

use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;

use super::json_viewer::{JsonViewerAction, JsonViewerDispatch};

const MAX_RENDERED_NODES: usize = 600;
const MAX_RENDER_DEPTH: usize = 32;
const LONG_STRING_THRESHOLD: usize = 120;
const COLLAPSED_PREVIEW_MAX_CHARS: usize = 72;

/// Attempts to parse `raw` as a structured JSON Object or Array.
/// Returns `None` for plain text, bare numbers, or bare strings so ordinary logs are not
/// misclassified as structured JSON.
#[must_use]
pub fn try_parse_json_structure(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed).ok()? {
        v @ (Value::Object(_) | Value::Array(_)) => Some(v),
        _ => None,
    }
}

/// Builds a standard JSONPath child segment (`$.request.model` or `$["content-type"]`).
#[must_use]
pub fn json_path_child(parent: &str, key: &str) -> String {
    let is_simple_ident = !key.is_empty()
        && key.bytes().enumerate().all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic() || b == b'_'
            } else {
                b.is_ascii_alphanumeric() || b == b'_'
            }
        });
    if is_simple_ident {
        format!("{parent}.{key}")
    } else {
        let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{parent}[\"{escaped}\"]")
    }
}

/// Builds a JSONPath array index segment (`$.messages[0]`).
#[must_use]
pub fn json_path_index(parent: &str, index: usize) -> String {
    format!("{parent}[{index}]")
}

/// Computes whether a container node at `(depth, child_count)` is currently expanded.
#[must_use]
pub fn is_node_expanded(
    node_key: &str,
    depth: usize,
    child_count: usize,
    expand_override: Option<bool>,
    toggled_paths: &HashSet<String>,
) -> bool {
    let default_open = match expand_override {
        Some(all) => all,
        None => depth == 0 || (depth == 1 && child_count <= 16),
    };
    if toggled_paths.contains(node_key) {
        !default_open
    } else {
        default_open
    }
}

/// Produces a concise inline summary for a collapsed Object or Array.
#[must_use]
pub fn format_collapsed_preview(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                return String::new();
            }
            let mut out = String::new();
            for (idx, (k, v)) in map.iter().take(3).enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(k);
                out.push_str(": ");
                out.push_str(&short_scalar_preview(v));
                if out.chars().count() >= COLLAPSED_PREVIEW_MAX_CHARS {
                    break;
                }
            }
            if map.len() > 3 || out.chars().count() >= COLLAPSED_PREVIEW_MAX_CHARS {
                out.push_str(", …");
            }
            truncate_chars(&out, COLLAPSED_PREVIEW_MAX_CHARS)
        }
        Value::Array(items) => {
            if items.is_empty() {
                return String::new();
            }
            let mut out = String::new();
            for (idx, item) in items.iter().take(3).enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(&short_scalar_preview(item));
                if out.chars().count() >= COLLAPSED_PREVIEW_MAX_CHARS {
                    break;
                }
            }
            if items.len() > 3 || out.chars().count() >= COLLAPSED_PREVIEW_MAX_CHARS {
                out.push_str(", …");
            }
            truncate_chars(&out, COLLAPSED_PREVIEW_MAX_CHARS)
        }
        _ => short_scalar_preview(value),
    }
}

fn short_scalar_preview(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let escaped = single_line_escape_preview(s, 28);
            format!("\"{escaped}\"")
        }
        Value::Array(a) => format!("[{}]", a.len()),
        Value::Object(o) => format!("{{{}}}", o.len()),
    }
}

fn single_line_escape_preview(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(s.len()) + 4);
    let mut count = 0usize;
    for ch in s.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        match ch {
            '\n' => {
                out.push_str("\\n");
                count += 2;
            }
            '\r' => {
                out.push_str("\\r");
                count += 2;
            }
            '\t' => {
                out.push_str("\\t");
                count += 2;
            }
            '"' => {
                out.push_str("\\\"");
                count += 2;
            }
            c => {
                out.push(c);
                count += 1;
            }
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

struct TreeRenderCtx<'a> {
    card_id: &'a str,
    expand_override: Option<bool>,
    toggled_paths: &'a HashSet<String>,
    expanded_strings: &'a HashSet<String>,
    dispatch: &'a JsonViewerDispatch,
    locale: Locale,
    pal: &'a DesktopPalette,
    rendered_nodes: usize,
    budget_hit: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_json_tree(
    card_id: &str,
    value: &Value,
    expand_override: Option<bool>,
    toggled_paths: &HashSet<String>,
    expanded_strings: &HashSet<String>,
    dispatch: &JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let mut ctx = TreeRenderCtx {
        card_id,
        expand_override,
        toggled_paths,
        expanded_strings,
        dispatch,
        locale,
        pal,
        rendered_nodes: 0,
        budget_hit: false,
    };

    let root = render_node(&mut ctx, None, "$", value, 0);
    let ct = pal.code_theme;

    v_flex()
        .id(ElementId::Name(format!("json-tree-root-{card_id}").into()))
        .w_full()
        .min_w_0()
        .font_family(pal.mono_font_family)
        .text_size(pal.code_font_size)
        .line_height(relative(1.58))
        .child(root)
        .when(ctx.budget_hit, |col| {
            col.child(
                div()
                    .mt_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(ct.header_bg)
                    .border_1()
                    .border_color(ct.border)
                    .text_size(pal.fonts.micro)
                    .text_color(ct.line_number)
                    .child(tr(
                        locale,
                        "Showing first 600 expanded nodes — collapse unrelated branches or use Copy to inspect the full JSON.",
                        "已展示前 600 个展开节点 — 可折叠无关分支以聚焦目标字段，或点击复制获取完整 JSON。",
                    )),
            )
        })
        .test_support()
        .into_any_element()
}

fn render_node(
    ctx: &mut TreeRenderCtx<'_>,
    key_label: Option<&str>,
    path: &str,
    value: &Value,
    depth: usize,
) -> AnyElement {
    if ctx.rendered_nodes >= MAX_RENDERED_NODES || depth > MAX_RENDER_DEPTH {
        ctx.budget_hit = true;
        return div().into_any_element();
    }
    ctx.rendered_nodes += 1;

    match value {
        Value::Object(map) => render_container(
            ctx,
            key_label,
            path,
            depth,
            "{",
            "}",
            map.len(),
            true,
            value,
            map.iter()
                .map(|(k, v)| (Some(k.as_str()), json_path_child(path, k), v))
                .collect(),
        ),
        Value::Array(items) => render_container(
            ctx,
            key_label,
            path,
            depth,
            "[",
            "]",
            items.len(),
            false,
            value,
            items
                .iter()
                .enumerate()
                .map(|(idx, v)| (None, json_path_index(path, idx), v))
                .collect(),
        ),
        _ => render_primitive_row(ctx, key_label, path, value),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_container<'a>(
    ctx: &mut TreeRenderCtx<'_>,
    key_label: Option<&str>,
    path: &str,
    depth: usize,
    open_ch: &'static str,
    close_ch: &'static str,
    count: usize,
    is_object: bool,
    raw_value: &Value,
    children: Vec<(Option<&'a str>, String, &'a Value)>,
) -> AnyElement {
    let pal = ctx.pal;
    let ct = pal.code_theme;
    let subtle_fg = ct.fg.opacity(if ct.is_dark { 0.65 } else { 0.62 });
    let bracket_color = ct.bracket_color(depth);
    let node_key = format!("{}:{path}", ctx.card_id);
    let row_group = SharedString::from(format!("jtr-{}-{path}", ctx.card_id));

    if count == 0 {
        return h_flex()
            .group(row_group.clone())
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2()
            .px_1()
            .py(px(1.5))
            .rounded_sm()
            .hover(|s| s.bg(ct.fg.opacity(0.05)))
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .pl(px(16.0))
                    .when_some(key_label, |row, k| row.child(render_key_fragment(k, pal)))
                    .child(
                        div()
                            .text_color(bracket_color)
                            .child(format!("{open_ch}{close_ch}")),
                    ),
            )
            .child(render_hover_actions(ctx, row_group, path, raw_value))
            .into_any_element();
    }

    let expanded = is_node_expanded(
        &node_key,
        depth,
        count,
        ctx.expand_override,
        ctx.toggled_paths,
    );
    let count_badge = if is_object {
        if count == 1 {
            "1 key".to_owned()
        } else {
            format!("{count} keys")
        }
    } else if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    };

    let dispatch_toggle = ctx.dispatch.clone();
    let toggle_key = node_key.clone();
    let collapsed_summary = if !expanded {
        Some(format_collapsed_preview(raw_value))
    } else {
        None
    };

    let header_row = h_flex()
        .id(ElementId::Name(format!("jtree-node-{node_key}").into()))
        .group(row_group.clone())
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_1()
        .py(px(1.5))
        .rounded_sm()
        .hover(|s| s.bg(ct.fg.opacity(0.05)))
        .on_click(move |_, _, cx| {
            (dispatch_toggle)(JsonViewerAction::TogglePath(toggle_key.clone()), cx);
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(
                    Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(pal.icon(12.0))
                    .text_color(subtle_fg),
                )
                .when_some(key_label, |row, k| row.child(render_key_fragment(k, pal)))
                .child(div().text_color(bracket_color).child(open_ch))
                .when(!expanded, |row| {
                    row.when_some(collapsed_summary.clone(), |r, preview| {
                        r.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(pal.fonts.micro)
                                .text_color(subtle_fg)
                                .child(preview),
                        )
                    })
                    .child(div().text_color(bracket_color).child(close_ch))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(0.5))
                        .rounded_sm()
                        .bg(ct.fg.opacity(if ct.is_dark { 0.09 } else { 0.06 }))
                        .text_size(pal.fonts.micro)
                        .text_color(subtle_fg)
                        .child(count_badge),
                ),
        )
        .child(render_hover_actions(ctx, row_group, path, raw_value))
        .test_support();

    if !expanded {
        return header_row.into_any_element();
    }

    let mut child_elements = Vec::with_capacity(children.len());
    for (child_key, child_path, child_val) in children {
        if ctx.rendered_nodes >= MAX_RENDERED_NODES {
            ctx.budget_hit = true;
            break;
        }
        child_elements.push(render_node(ctx, child_key, &child_path, child_val, depth + 1));
    }

    v_flex()
        .w_full()
        .min_w_0()
        .child(header_row)
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .ml(px(7.0))
                .pl_3()
                .border_l_1()
                .border_color(ct.indent_guide)
                .children(child_elements),
        )
        .child(
            div()
                .pl(px(16.0))
                .py(px(0.5))
                .text_color(bracket_color)
                .child(close_ch),
        )
        .into_any_element()
}

fn render_primitive_row(
    ctx: &TreeRenderCtx<'_>,
    key_label: Option<&str>,
    path: &str,
    value: &Value,
) -> AnyElement {
    let pal = ctx.pal;
    let ct = pal.code_theme;
    let row_group = SharedString::from(format!("jtr-{}-{path}", ctx.card_id));
    let str_key = format!("{}:{path}", ctx.card_id);

    if let Value::String(s) = value {
        let line_count = s.lines().count().max(1);
        let is_multiline_or_long = s.contains('\n') || s.chars().count() > LONG_STRING_THRESHOLD;
        let is_expanded = is_multiline_or_long && ctx.expanded_strings.contains(&str_key);
        let preview = if is_multiline_or_long {
            format!("\"{}\"", single_line_escape_preview(s, LONG_STRING_THRESHOLD))
        } else {
            serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
        };

        let dispatch_str = ctx.dispatch.clone();
        let toggle_str_key = str_key.clone();
        let expand_label = if is_expanded {
            tr(ctx.locale, "Collapse", "收起").to_owned()
        } else if line_count > 1 {
            match ctx.locale {
                Locale::ZhCn => format!("多行预览 ({line_count} 行)"),
                Locale::EnUs => format!("View {line_count} lines"),
            }
        } else {
            tr(ctx.locale, "Expand", "展开").to_owned()
        };

        return v_flex()
            .w_full()
            .min_w_0()
            .child(
                h_flex()
                    .group(row_group.clone())
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_1()
                    .py(px(1.5))
                    .rounded_sm()
                    .hover(|st| st.bg(ct.fg.opacity(0.05)))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .pl(px(16.0))
                            .when_some(key_label, |row, k| row.child(render_key_fragment(k, pal)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(ct.string)
                                    .child(preview),
                            )
                            .when(is_multiline_or_long, |row| {
                                row.child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("jtree-str-toggle-{str_key}").into(),
                                        ))
                                        .flex_shrink_0()
                                        .cursor_pointer()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(pal.accent_soft)
                                        .text_size(pal.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.accent)
                                        .hover(|st| st.opacity(0.85))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            (dispatch_str)(
                                                JsonViewerAction::ToggleString(
                                                    toggle_str_key.clone(),
                                                ),
                                                cx,
                                            );
                                        })
                                        .child(expand_label)
                                        .test_support(),
                                )
                            }),
                    )
                    .child(render_hover_actions(ctx, row_group, path, value)),
            )
            .when(is_expanded, |col| {
                col.child(
                    div()
                        .id(ElementId::Name(format!("jtree-str-body-{str_key}").into()))
                        .ml(px(28.0))
                        .mr_2()
                        .my_1()
                        .p_2p5()
                        .rounded_md()
                        .bg(ct.header_bg)
                        .border_1()
                        .border_color(ct.border)
                        .border_l_2()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.code_font_size)
                        .text_color(ct.fg)
                        .child(s.clone())
                        .test_support(),
                )
            })
            .into_any_element();
    }

    let value_el: AnyElement = match value {
        Value::Number(n) => div().text_color(ct.number).child(n.to_string()).into_any_element(),
        Value::Bool(b) => div()
            .text_color(ct.boolean)
            .font_weight(gpui_kit::FontWeight::MEDIUM)
            .child(if *b { "true" } else { "false" })
            .into_any_element(),
        Value::Null => div()
            .text_color(ct.null_literal)
            .italic()
            .child("null")
            .into_any_element(),
        _ => div().into_any_element(),
    };

    h_flex()
        .group(row_group.clone())
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_1()
        .py(px(1.5))
        .rounded_sm()
        .hover(|s| s.bg(ct.fg.opacity(0.05)))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_baseline()
                .gap_1()
                .pl(px(16.0))
                .when_some(key_label, |row, k| row.child(render_key_fragment(k, pal)))
                .child(value_el),
        )
        .child(render_hover_actions(ctx, row_group, path, value))
        .into_any_element()
}

fn render_key_fragment(key: &str, pal: &DesktopPalette) -> AnyElement {
    let ct = pal.code_theme;
    h_flex()
        .flex_shrink_0()
        .items_baseline()
        .child(div().text_color(ct.punctuation).child("\""))
        .child(div().text_color(ct.property).child(key.to_owned()))
        .child(div().text_color(ct.punctuation).child("\":"))
        .into_any_element()
}

fn render_hover_actions(
    ctx: &TreeRenderCtx<'_>,
    row_group: SharedString,
    path: &str,
    value: &Value,
) -> AnyElement {
    let ct = ctx.pal.code_theme;
    let subtle_fg = ct.fg.opacity(if ct.is_dark { 0.70 } else { 0.65 });
    let path_owned = path.to_owned();
    let val_copy = match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    let dispatch_path = ctx.dispatch.clone();
    let dispatch_val = ctx.dispatch.clone();
    let locale = ctx.locale;
    let path_for_toast = path_owned.clone();

    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .opacity(0.0)
        .group_hover(row_group, |s| s.opacity(1.0))
        .child(
            div()
                .id(ElementId::Name(
                    format!("jtree-cp-path-{}-{path}", ctx.card_id).into(),
                ))
                .cursor_pointer()
                .px_1p5()
                .py(px(1.0))
                .rounded_sm()
                .bg(ct.header_bg)
                .border_1()
                .border_color(ct.border)
                .text_size(ctx.pal.fonts.micro)
                .text_color(subtle_fg)
                .hover(|s| s.text_color(ct.fg))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(path_owned.clone()));
                    (dispatch_path)(
                        JsonViewerAction::NotifyCopied {
                            title: tr(locale, "Copied JSONPath", "已复制 JSONPath"),
                            detail: Some(path_for_toast.clone()),
                        },
                        cx,
                    );
                })
                .child(tr(locale, "Path", "路径"))
                .test_support(),
        )
        .child(
            div()
                .id(ElementId::Name(
                    format!("jtree-cp-val-{}-{path}", ctx.card_id).into(),
                ))
                .cursor_pointer()
                .px_1p5()
                .py(px(1.0))
                .rounded_sm()
                .bg(ct.header_bg)
                .border_1()
                .border_color(ct.border)
                .text_size(ctx.pal.fonts.micro)
                .text_color(subtle_fg)
                .hover(|s| s.text_color(ct.fg))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(val_copy.clone()));
                    (dispatch_val)(
                        JsonViewerAction::NotifyCopied {
                            title: tr(locale, "Copied value", "已复制节点值"),
                            detail: None,
                        },
                        cx,
                    );
                })
                .child(tr(locale, "Copy", "复制"))
                .test_support(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_path_handles_identifiers_special_keys_and_indices() {
        assert_eq!(json_path_child("$", "request"), "$.request");
        assert_eq!(json_path_child("$.headers", "content-type"), "$.headers[\"content-type\"]");
        assert_eq!(json_path_index("$.messages", 2), "$.messages[2]");
    }

    #[test]
    fn try_parse_json_structure_accepts_objects_and_arrays_only() {
        assert!(try_parse_json_structure("{\"ok\": true}").is_some());
        assert!(try_parse_json_structure("[1, 2, 3]").is_some());
        assert!(try_parse_json_structure("42").is_none());
        assert!(try_parse_json_structure("\"hello\"").is_none());
        assert!(try_parse_json_structure("plain log line").is_none());
    }

    #[test]
    fn collapsed_preview_summarizes_objects_and_arrays() {
        let obj = json!({"model": "claude-4", "stream": true, "tokens": 120, "extra": 1});
        let summary = format_collapsed_preview(&obj);
        assert!(summary.contains("model: \"claude-4\"") || summary.contains("stream: true"));
        assert!(summary.ends_with('…'));

        let arr = json!([1, 2, 3, 4]);
        let arr_summary = format_collapsed_preview(&arr);
        assert!(arr_summary.contains("1, 2, 3"));
    }

    #[test]
    fn node_expansion_respects_defaults_overrides_and_toggles() {
        let mut toggled = HashSet::new();
        assert!(is_node_expanded("c:$", 0, 5, None, &toggled));
        assert!(is_node_expanded("c:$.a", 1, 5, None, &toggled));
        assert!(!is_node_expanded("c:$.big", 1, 25, None, &toggled));
        assert!(!is_node_expanded("c:$.a.b", 2, 2, None, &toggled));

        toggled.insert("c:$.a.b".to_owned());
        assert!(is_node_expanded("c:$.a.b", 2, 2, None, &toggled));
        assert!(!is_node_expanded("c:$.a.b", 2, 2, Some(true), &toggled));
    }
}
