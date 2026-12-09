use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};
use qioqio_core::{ChatMessage, Role};

use crate::domain::LlmCallTraceEntry;
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::code_view::{
    JsonViewerDispatch, JsonViewerStateRef, render_json_card, render_selectable_code_body_compact,
    try_parse_json_structure,
};
use crate::ui::controls::{ControlSize, ControlTone, action_button};

use super::detail::{copy_chip_button, kv_inline, meta_chip};

const MESSAGE_PREVIEW_CHARS: usize = 420;

pub(super) fn render_request_tab(
    app_state: &Entity<AppState>,
    call: &LlmCallTraceEntry,
    sys_expanded: bool,
    expanded_msgs: &HashSet<usize>,
    expand_all_msgs: bool,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let mut col = v_flex().w_full().min_w_0().gap_3p5();

    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(eff) = call.request.reasoning_effort {
        params.push(("reasoning_effort", format!("{eff:?}")));
    }
    if let Some(t) = call.request.temperature {
        params.push(("temperature", format!("{t:.2}")));
    }
    if let Some(m) = call.request.max_tokens {
        params.push(("max_tokens", m.to_string()));
    }
    if let Some(ref hint) = call.request.cache_hint {
        params.push(("cache_mode", format!("{:?}", hint.mode)));
    }
    if !params.is_empty() {
        col = col.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .children(params.into_iter().map(|(k, v)| kv_inline(k, v, pal))),
        );
    }

    if !call.request.static_system_prefix.is_empty() {
        let char_count = call.request.static_system_prefix.chars().count();
        let st_toggle = app_state.clone();
        let prefix_copy = call.request.static_system_prefix.clone();
        let prefix_body = call.request.static_system_prefix.clone();
        col = col.child(
            v_flex()
                .w_full()
                .rounded_lg()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("trace-sys-prefix-toggle")
                        .cursor_pointer()
                        .w_full()
                        .px_3()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_call_trace_system_prefix();
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(if sys_expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(pal.icon(14.0))
                                    .text_color(pal.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child("System Prefix"),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_family(pal.mono_font_family)
                                        .text_color(pal.text_muted)
                                        .child(format!("{char_count} chars")),
                                ),
                        )
                        .child(copy_chip_button(
                            "trace-copy-sys-prefix",
                            app_state,
                            prefix_copy,
                            tr(locale, "Copied system prefix", "已复制 System Prefix"),
                            locale,
                            pal,
                        ))
                        .test_support(),
                )
                .when(sys_expanded, |card| {
                    let ct = pal.code_theme;
                    card.child(
                        div()
                            .id("trace-sys-prefix-body")
                            .w_full()
                            .p_3()
                            .border_t_1()
                            .border_color(ct.border)
                            .bg(ct.bg)
                            .child(render_selectable_code_body_compact(
                                &format!("trace-sys-prefix-{}", call.id),
                                "markdown",
                                &prefix_body,
                                pal,
                            ))
                            .test_support(),
                    )
                }),
        );
    }

    let msg_len = if !call.request.messages.is_empty() {
        call.request.messages.len()
    } else {
        call.message_count_hint
    };
    let st_expand_all = app_state.clone();
    col = col.child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(pal.fonts.xs)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(pal.text_primary)
                    .child(format!("Messages ({msg_len})")),
            )
            .when(!call.request.messages.is_empty(), |row| {
                row.child(
                    action_button(
                        "trace-msg-expand-all",
                        if expand_all_msgs {
                            tr(locale, "Collapse long", "折叠长消息")
                        } else {
                            tr(locale, "Expand all", "展开全部")
                        },
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        pal,
                    )
                    .on_click(move |_, _, cx| {
                        st_expand_all.update(cx, |s, cx| {
                            s.store.toggle_call_trace_all_messages();
                            cx.notify();
                        });
                    }),
                )
            }),
    );

    if call.request.messages.is_empty() {
        col = col.child(
            div()
                .p_3()
                .rounded_lg()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .text_size(pal.fonts.xs)
                .text_color(pal.text_muted)
                .child(tr(
                    locale,
                    "No full message payloads captured for this entry.",
                    "该条目未包含完整消息体原文。",
                )),
        );
    } else {
        for (idx, msg) in call.request.messages.iter().enumerate() {
            let is_expanded = expand_all_msgs || expanded_msgs.contains(&idx);
            col = col.child(render_message_card(
                app_state,
                &call.id,
                idx,
                msg,
                is_expanded,
                locale,
                pal,
            ));
        }
    }

    col.into_any_element()
}

fn render_message_card(
    app_state: &Entity<AppState>,
    call_id: &str,
    idx: usize,
    msg: &ChatMessage,
    is_expanded: bool,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let (role_label, role_fg, role_bg) = match msg.role {
        Role::System => ("system", pal.text_secondary, pal.bg_canvas),
        Role::User => ("user", pal.accent, pal.accent_soft),
        Role::Assistant => ("assistant", pal.success, pal.bg_canvas),
        Role::Tool => ("tool", pal.warning, pal.warning_soft),
    };
    let char_count = msg.content.chars().count();
    let is_long = char_count > MESSAGE_PREVIEW_CHARS;
    let display_text = if is_long && !is_expanded {
        let preview: String = msg.content.chars().take(MESSAGE_PREVIEW_CHARS).collect();
        format!("{preview}…")
    } else {
        msg.content.clone()
    };
    let st_toggle = app_state.clone();
    let copy_payload = serde_json::to_string_pretty(msg).unwrap_or_else(|_| msg.content.clone());

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_lg()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.border_subtle)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_muted)
                                .child(format!("[{idx}]")),
                        )
                        .child(meta_chip(role_label, role_fg, role_bg, pal))
                        .when_some(msg.tool_name.as_ref(), |row, tname| {
                            row.child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .font_family(pal.mono_font_family)
                                    .text_color(pal.text_secondary)
                                    .truncate()
                                    .child(tname.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_muted)
                                .child(format!("{char_count} chars")),
                        ),
                )
                .child(copy_chip_button(
                    ElementId::Name(format!("trace-copy-msg-{idx}").into()),
                    app_state,
                    copy_payload,
                    tr(locale, "Copied message", "已复制消息"),
                    locale,
                    pal,
                )),
        )
        .when_some(
            msg.reasoning_content.as_ref().filter(|r| !r.is_empty()),
            |card, reasoning| {
                card.child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .bg(pal.bg_canvas)
                        .border_b_1()
                        .border_color(pal.border_subtle)
                        .border_l_2()
                        .text_size(pal.fonts.xs)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .child(format!("Thinking:\n{reasoning}")),
                )
            },
        )
        .when(!display_text.is_empty(), |card| {
            let ct = pal.code_theme;
            let (body_lang, body_text) = if msg.role == Role::Tool
                && let Some(val) = try_parse_json_structure(&display_text)
            {
                let pretty =
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| display_text.clone());
                ("json", pretty)
            } else {
                ("text", display_text)
            };
            card.child(
                div()
                    .w_full()
                    .p_3()
                    .bg(ct.bg)
                    .child(render_selectable_code_body_compact(
                        &format!("trace-msg-{call_id}-{idx}"),
                        body_lang,
                        &body_text,
                        pal,
                    )),
            )
        })
        .when(!msg.tool_calls.is_empty(), |card| {
            let ct = pal.code_theme;
            card.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(pal.border_subtle)
                    .children(msg.tool_calls.iter().enumerate().map(|(tc_ix, tc)| {
                        let args_str = serde_json::to_string_pretty(&tc.arguments)
                            .unwrap_or_else(|_| tc.arguments.to_string());
                        let copy_args = args_str.clone();
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .rounded_lg()
                            .bg(ct.bg)
                            .border_1()
                            .border_color(ct.border)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .w_full()
                                    .px_2p5()
                                    .py_1()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .bg(ct.header_bg)
                                    .border_b_1()
                                    .border_color(ct.border)
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .font_family(pal.mono_font_family)
                                                    .text_color(pal.accent)
                                                    .truncate()
                                                    .child(format!(
                                                        "→ {} ({})",
                                                        tc.name,
                                                        tc.call_id.as_str()
                                                    )),
                                            )
                                            .child(meta_chip(
                                                "JSON",
                                                pal.accent,
                                                pal.accent_soft,
                                                pal,
                                            )),
                                    )
                                    .child(copy_chip_button(
                                        ElementId::Name(
                                            format!("trace-copy-req-tc-{idx}-{tc_ix}").into(),
                                        ),
                                        app_state,
                                        copy_args,
                                        tr(locale, "Copied arguments", "已复制参数"),
                                        locale,
                                        pal,
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .child(render_selectable_code_body_compact(
                                        &format!("trace-req-tc-{call_id}-{idx}-{tc_ix}"),
                                        "json",
                                        &args_str,
                                        pal,
                                    )),
                            )
                    })),
            )
        })
        .when(is_long, |card| {
            card.child(
                h_flex()
                    .id(ElementId::Name(format!("trace-msg-toggle-{idx}").into()))
                    .cursor_pointer()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .justify_center()
                    .border_t_1()
                    .border_color(pal.border_subtle)
                    .hover(|s| s.bg(pal.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        st_toggle.update(cx, |s, cx| {
                            s.store.toggle_call_trace_message(idx);
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(pal.accent)
                            .child(if is_expanded {
                                tr(locale, "Collapse", "收起").to_owned()
                            } else {
                                match locale {
                                    Locale::ZhCn => format!("展开全文 ({char_count} 字符)"),
                                    Locale::EnUs => format!("Show full text ({char_count} chars)"),
                                }
                            }),
                    )
                    .test_support(),
            )
        })
        .into_any_element()
}

pub(super) fn render_tools_tab(
    app_state: &Entity<AppState>,
    call: &LlmCallTraceEntry,
    expanded_tools: &HashSet<String>,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let visible_set: HashSet<&str> = call
        .request
        .visible_tools
        .iter()
        .map(String::as_str)
        .collect();

    if call.request.tools.is_empty() && call.request.visible_tools.is_empty() {
        return div()
            .p_4()
            .rounded_lg()
            .bg(pal.bg_surface)
            .border_1()
            .border_color(pal.border_subtle)
            .text_size(pal.fonts.xs)
            .text_color(pal.text_muted)
            .child(tr(
                locale,
                "No tools were attached to this model request.",
                "本次模型请求未附带任何工具定义。",
            ))
            .into_any_element();
    }

    let mut col = v_flex().w_full().min_w_0().gap_2p5();
    col = col.child(
        div()
            .text_size(pal.fonts.xs)
            .text_color(pal.text_secondary)
            .child(match locale {
                Locale::ZhCn => format!(
                    "可见工具：{} / 总注册工具：{}",
                    call.request.visible_tools.len(),
                    call.request.tools.len().max(call.request.visible_tools.len())
                ),
                Locale::EnUs => format!(
                    "Visible tools: {} / Registered tools: {}",
                    call.request.visible_tools.len(),
                    call.request.tools.len().max(call.request.visible_tools.len())
                ),
            }),
    );

    if call.request.tools.is_empty() {
        col = col.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .children(call.request.visible_tools.iter().map(|name| {
                    meta_chip(name, pal.text_primary, pal.bg_surface, pal)
                })),
        );
        return col.into_any_element();
    }

    for tool in &call.request.tools {
        let is_visible = visible_set.is_empty() || visible_set.contains(tool.name.as_str());
        let is_expanded = expanded_tools.contains(&tool.name);
        let tname_toggle = tool.name.clone();
        let st_toggle = app_state.clone();
        let schema_str = serde_json::to_string_pretty(&tool.parameters_schema)
            .unwrap_or_else(|_| format!("{:?}", tool.parameters_schema));

        col = col.child(
            v_flex()
                .w_full()
                .rounded_lg()
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_subtle)
                .overflow_hidden()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("trace-tool-row-{}", tool.name).into()))
                        .cursor_pointer()
                        .w_full()
                        .px_3()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            let name = tname_toggle.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_call_trace_tool(name);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(if is_expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(pal.icon(13.0))
                                    .text_color(pal.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .font_family(pal.mono_font_family)
                                        .text_color(pal.text_primary)
                                        .child(tool.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(tool.description.clone()),
                                ),
                        )
                        .child(meta_chip(
                            if is_visible {
                                tr(locale, "visible", "可见")
                            } else {
                                tr(locale, "deferred", "延迟/隐藏")
                            },
                            if is_visible {
                                pal.success
                            } else {
                                pal.text_muted
                            },
                            pal.bg_canvas,
                            pal,
                        ))
                        .test_support(),
                )
                .when(is_expanded, |card| {
                    card.child(
                        v_flex()
                            .w_full()
                            .p_3()
                            .gap_2p5()
                            .border_t_1()
                            .border_color(pal.border_subtle)
                            .bg(pal.bg_canvas)
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_secondary)
                                    .child(tool.description.clone()),
                            )
                            .child(render_json_card(
                                &format!("tool-schema-{}-{}", call.id, tool.name),
                                tr(locale, "Parameters Schema", "参数 Schema"),
                                &schema_str,
                                None,
                                false,
                                false,
                                false,
                                json_state,
                                json_dispatch.clone(),
                                locale,
                                pal,
                            )),
                    )
                }),
        );
    }

    col.into_any_element()
}
