//! Event timeline rendering for `ChildPage` (subagent prompt, collapsible thinking
//! disclosures, tool calls with expandable output preview, assistant replies, and
//! direct user messages).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, relative,
};

use crate::domain::ToolStatus;
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::state::app_state::child_threads::{ChildEvent, ChildKey, ChildStatus, ChildThread};
use crate::theme::DesktopPalette;
use crate::ui::messages_timeline::code_block::render_selectable_markdown_chunk;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_child_event(
    app: &Entity<AppState>,
    key: &ChildKey,
    child: &ChildThread,
    index: usize,
    event: &ChildEvent,
    last_message: Option<usize>,
    p: &DesktopPalette,
    locale: Locale,
) -> Option<AnyElement> {
    match event {
        ChildEvent::Step(_) => None,
        ChildEvent::Prompt { text } => Some(render_prompt_bubble(app, key, index, text, p, locale)),
        ChildEvent::Thinking { text, duration_ms } => Some(render_thinking_block(
            app,
            key,
            index,
            text,
            *duration_ms,
            !child.collapsed_thinking.contains(&index),
            p,
            locale,
        )),
        ChildEvent::Assistant { text } => {
            Some(render_assistant_reply(app, key, index, text, p, locale))
        }
        ChildEvent::Tool {
            name,
            target,
            output_preview,
            failed,
        } => Some(render_tool_row(
            app,
            key,
            index,
            name,
            target,
            output_preview,
            *failed,
            child.expanded_tools.contains(&index),
            p,
            locale,
        )),
        ChildEvent::Message { text, received } => Some(render_user_message(
            child.status,
            index,
            last_message,
            text,
            *received,
            p,
            locale,
        )),
    }
}

fn render_prompt_bubble(
    app: &Entity<AppState>,
    key: &ChildKey,
    index: usize,
    text: &str,
    p: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let chunk_id = format!("child-prompt-{}-{index}", key.call);
    let el_id: ElementId = if index == 0 {
        "child-prompt".into()
    } else {
        ElementId::Name(format!("child-prompt-{index}").into())
    };
    v_flex()
        .id(el_id)
        .test_support()
        .w_full()
        .min_w_0()
        .items_end()
        .gap_1()
        .child(
            div()
                .text_size(p.fonts.xs)
                .text_color(p.text_muted)
                .child(tr(locale, "Delegated task", "委派任务")),
        )
        .child(
            div()
                .max_w_full()
                .min_w_0()
                .bg(p.bg_message_user)
                .rounded_lg()
                .px_3()
                .py_2()
                .child(render_selectable_markdown_chunk(
                    app,
                    &chunk_id,
                    text.to_owned(),
                    p.fonts.body,
                    p.text_primary,
                    relative(1.55),
                    p,
                    locale,
                )),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_thinking_block(
    app: &Entity<AppState>,
    key: &ChildKey,
    index: usize,
    text: &str,
    duration_ms: u64,
    expanded: bool,
    p: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let base_label = tr(locale, "Reasoning", "思考过程");
    let label = if duration_ms >= 100 {
        format!("{base_label} · {:.1}s", duration_ms as f64 / 1000.0)
    } else {
        base_label.to_owned()
    };
    let toggle_app = app.clone();
    let toggle_key = key.clone();
    let chunk_id = format!("child-think-txt-{}-{index}", key.call);

    v_flex()
        .id(ElementId::Name(format!("child-thinking-{index}").into()))
        .test_support()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(
            h_flex()
                .id(ElementId::Name(format!("child-thinking-hdr-{index}").into()))
                .test_support()
                .cursor_pointer()
                .items_center()
                .gap_1p5()
                .px_1()
                .py_0p5()
                .rounded_md()
                .text_size(p.fonts.sm)
                .text_color(p.text_muted)
                .hover(|s| {
                    s.bg(p.bg_row_hover.opacity(0.65))
                        .text_color(p.text_primary)
                })
                .on_click(move |_, _, cx| {
                    toggle_app.update(cx, |s, cx| {
                        s.store.toggle_child_thinking_collapsed(&toggle_key, index);
                        cx.notify();
                    });
                })
                .child(
                    Icon::new(if expanded {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(p.controls.chevron_sz)
                    .flex_shrink_0(),
                )
                .child(div().min_w_0().truncate().child(label)),
        )
        .when(expanded, |col| {
            col.child(
                div()
                    .id(ElementId::Name(format!("child-thinking-body-{index}").into()))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .ml_2()
                    .pl_3()
                    .border_l_2()
                    .border_color(p.border_subtle)
                    .child(render_selectable_markdown_chunk(
                        app,
                        &chunk_id,
                        text.to_owned(),
                        p.fonts.sm,
                        p.text_secondary,
                        relative(1.55),
                        p,
                        locale,
                    )),
            )
        })
        .into_any_element()
}

fn render_assistant_reply(
    app: &Entity<AppState>,
    key: &ChildKey,
    index: usize,
    text: &str,
    p: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let chunk_id = format!("child-asst-{}-{index}", key.call);
    v_flex()
        .id(ElementId::Name(format!("child-assistant-{index}").into()))
        .test_support()
        .w_full()
        .min_w_0()
        .child(render_selectable_markdown_chunk(
            app,
            &chunk_id,
            text.to_owned(),
            p.fonts.body,
            p.text_primary,
            relative(1.6),
            p,
            locale,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_tool_row(
    app: &Entity<AppState>,
    key: &ChildKey,
    index: usize,
    name: &str,
    target: &str,
    output_preview: &str,
    failed: bool,
    expanded: bool,
    p: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let display_name = match name {
        "read" | "Read" => tr(locale, "Read", "读取文件"),
        "write" | "Write" => tr(locale, "Write", "写入文件"),
        "edit" | "Edit" | "hashline_edit" => tr(locale, "Edit", "编辑文件"),
        "bash_pty" | "Bash" | "bash" => tr(locale, "Bash", "运行命令"),
        "Grep" | "audited_rg" => tr(locale, "Search", "搜索代码"),
        "Glob" | "glob" => tr(locale, "Glob", "查找文件"),
        "TodoWrite" | "todo" => tr(locale, "Todo", "更新待办"),
        _ => name,
    };
    let status = if failed {
        tr(locale, "Failed", "失败")
    } else {
        tr(locale, "Completed", "已完成")
    };
    let has_preview = !output_preview.trim().is_empty();
    let toggle_app = app.clone();
    let toggle_key = key.clone();

    let mut header = h_flex()
        .id(ElementId::Name(format!("child-tool-{index}").into()))
        .test_support()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_1p5()
        .py_1()
        .rounded_md()
        .text_size(p.fonts.xs)
        .text_color(if failed { p.danger } else { p.text_secondary })
        .child(
            Icon::new(if failed {
                LucideIcon::CircleAlert
            } else {
                LucideIcon::Check
            })
            .size(p.controls.icon_sm)
            .flex_shrink_0(),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(display_name.to_owned()),
        )
        .when(!target.trim().is_empty(), |row| {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(p.text_muted)
                    .child(target.to_owned()),
            )
        })
        .when(target.trim().is_empty(), |row| {
            row.child(div().text_color(p.text_muted).child(format!("· {status}")))
        })
        .when(has_preview, |row| {
            row.child(
                Icon::new(if expanded {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(p.controls.chevron_sz)
                .text_color(p.text_muted)
                .flex_shrink_0(),
            )
        });

    if has_preview {
        header = header
            .cursor_pointer()
            .hover(|s| s.bg(p.bg_row_hover.opacity(0.65)))
            .on_click(move |_, _, cx| {
                toggle_app.update(cx, |s, cx| {
                    s.store.toggle_child_tool_expanded(&toggle_key, index);
                    cx.notify();
                });
            });
    }

    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(header)
        .when(has_preview && expanded, |col| {
            col.child(
                div()
                    .id(ElementId::Name(format!("child-tool-out-{index}").into()))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .ml_4()
                    .px_2p5()
                    .py_2()
                    .rounded_md()
                    .bg(p.bg_surface)
                    .border_1()
                    .border_color(p.border_subtle)
                    .text_size(p.fonts.xs)
                    .text_color(p.text_secondary)
                    .child(output_preview.to_owned()),
            )
        })
        .into_any_element()
}

fn render_user_message(
    child_status: ChildStatus,
    index: usize,
    last_message: Option<usize>,
    text: &str,
    received: bool,
    p: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let receipt = if received {
        tr(locale, "Received by subagent", "子代理已接收")
    } else if child_status == ChildStatus::Live {
        tr(locale, "Queued in subagent session", "已进入子会话队列")
    } else {
        tr(locale, "Queued · Receipt unconfirmed", "已入队，未确认接收")
    };
    v_flex()
        .w_full()
        .items_end()
        .gap_1()
        .child(
            div()
                .max_w_full()
                .bg(p.bg_message_user)
                .rounded_lg()
                .px_3()
                .py_2()
                .child(text.to_owned()),
        )
        .child(
            div()
                .text_size(p.fonts.xs)
                .text_color(p.text_muted)
                .child(receipt)
                .map(|label| {
                    if received && last_message == Some(index) {
                        label.id("child-received").test_support().into_any_element()
                    } else {
                        label.into_any_element()
                    }
                }),
        )
        .into_any_element()
}

/// Fixed, benign examples for Developer Tools. These do not create events,
/// establish receipts, or give the sample a composer.
pub(super) fn render_demo_transcript(
    locale: Locale,
    status: ToolStatus,
    p: &DesktopPalette,
) -> impl IntoElement {
    let message = tr(
        locale,
        "Can you review this outline and suggest a clearer order?",
        "帮我看下这份提纲，章节顺序怎么排更清楚？",
    );
    let reply = tr(
        locale,
        "The examples come before readers know what the document is for. I'd start with the goal, then explain the steps and end with one example.",
        "现在示例出现得有点早，读者还不知道这份文档要解决什么问题。建议先讲目标，再讲步骤，最后放一个完整示例。",
    );
    v_flex()
        .w_full()
        .gap_3()
        .child(
            v_flex()
                .id("child-demo-prompt")
                .test_support()
                .w_full()
                .items_end()
                .gap_1()
                .child(div().text_size(p.fonts.xs).text_color(p.text_secondary).child(tr(
                    locale, "Main conversation · demo", "主会话 · 演示",
                )))
                .child(
                    div()
                        .bg(p.bg_message_user)
                        .rounded_lg()
                        .px_3()
                        .py_2()
                        .text_size(p.fonts.body)
                        .child(message),
                ),
        )
        .when(status == ToolStatus::Success, |column| {
            column.child(
                v_flex()
                    .id("child-demo-reply")
                    .test_support()
                    .w_full()
                    .gap_1()
                    .child(div().text_size(p.fonts.xs).text_color(p.text_secondary).child(tr(
                        locale, "Subagent · demo", "子智能体 · 演示",
                    )))
                    .child(div().text_size(p.fonts.body).child(reply)),
            )
        })
}

/// Formats compact inline summary counters for the subagent header (e.g. `· 12 段思考 · 28 次工具`).
pub(super) fn format_event_counts(events: &[ChildEvent], locale: Locale) -> Option<String> {
    let thinking_cnt = events
        .iter()
        .filter(|e| matches!(e, ChildEvent::Thinking { .. }))
        .count();
    let tool_cnt = events
        .iter()
        .filter(|e| matches!(e, ChildEvent::Tool { .. }))
        .count();
    let mut parts = Vec::new();
    if thinking_cnt > 0 {
        parts.push(match locale {
            Locale::ZhCn => format!("{thinking_cnt} 段思考"),
            Locale::EnUs => {
                if thinking_cnt == 1 {
                    "1 thought".to_owned()
                } else {
                    format!("{thinking_cnt} thoughts")
                }
            }
        });
    }
    if tool_cnt > 0 {
        parts.push(match locale {
            Locale::ZhCn => format!("{tool_cnt} 次工具"),
            Locale::EnUs => {
                if tool_cnt == 1 {
                    "1 tool".to_owned()
                } else {
                    format!("{tool_cnt} tools")
                }
            }
        });
    }
    (!parts.is_empty()).then(|| format!("· {}", parts.join(" · ")))
}
