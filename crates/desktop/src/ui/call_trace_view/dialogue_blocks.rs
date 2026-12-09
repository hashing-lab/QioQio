//! Shared semantic dialogue cards & inline search-highlight renderer for Call Trace V2.
//!
//! Reused across:
//! - Conversation Stream view (`stream.rs`)
//! - Single-call Inspector (`detail.rs`, `detail_request.rs`)
//! - `Raw JSON → Dialogue` direct conversation rendering.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, ElementId, Entity, HighlightStyle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledText, div,
    px, relative, rgb,
};

use crate::domain::{
    DialogueBlock, DialogueBlockKind, HighlightSegmentKind, ToastLevel, format_duration_compact,
    format_local_datetime, split_highlight_segments,
};
use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::infra::syntax::global_highlighter;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::code_view::{
    render_selectable_code_body_compact, render_treesitter_code_card, try_parse_json_structure,
};
use crate::ui::messages_timeline::code_block::render_selectable_markdown_chunk;

/// Active search highlight context passed down into dialogue blocks.
#[derive(Clone, Copy)]
pub(super) struct BlockSearchHighlight<'a> {
    pub query: &'a str,
    pub hit_count: usize,
    pub active_match_index: Option<usize>,
}

/// Renders plain or monospace text with GPUI-native inline highlights for search matches.
pub(super) fn render_highlighted_text(
    text: &str,
    query: &str,
    active_match_index: Option<usize>,
    is_mono: bool,
    pal: &DesktopPalette,
) -> AnyElement {
    let segments = split_highlight_segments(text, query, active_match_index);
    let match_bg: Hsla = if pal.is_dark {
        Hsla::from(rgb(0xF59E0B)).opacity(0.28)
    } else {
        Hsla::from(rgb(0xF59E0B)).opacity(0.26)
    };
    let active_bg: Hsla = if pal.is_dark {
        Hsla::from(rgb(0xF59E0B)).opacity(0.62)
    } else {
        Hsla::from(rgb(0xF59E0B)).opacity(0.55)
    };
    let active_fg: Hsla = if pal.is_dark {
        Hsla::from(rgb(0x111318))
    } else {
        pal.text_primary
    };

    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = segments
        .into_iter()
        .filter_map(|(range, kind)| match kind {
            HighlightSegmentKind::Plain => None,
            HighlightSegmentKind::Match => Some((
                range,
                HighlightStyle {
                    background_color: Some(match_bg),
                    ..Default::default()
                },
            )),
            HighlightSegmentKind::ActiveMatch => Some((
                range,
                HighlightStyle {
                    background_color: Some(active_bg),
                    color: Some(active_fg),
                    font_weight: Some(gpui_kit::FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )),
        })
        .collect();

    let styled = StyledText::new(text.to_owned()).with_highlights(highlights);
    div()
        .w_full()
        .min_w_0()
        .when(is_mono, |d| {
            d.font_family(pal.mono_font_family)
                .text_size(pal.code_font_size)
                .line_height(relative(1.6))
        })
        .when(!is_mono, |d| {
            d.text_size(pal.fonts.sm).line_height(relative(1.62))
        })
        .text_color(pal.text_primary)
        .child(styled)
        .into_any_element()
}

/// Renders Markdown rich prose + fenced syntax-highlighted code blocks (or falls back to
/// inline search-highlighted text when search matches inside this block).
pub(super) fn render_markdown_or_highlighted(
    app_state: &Entity<AppState>,
    key: &str,
    markdown: &str,
    search: Option<BlockSearchHighlight<'_>>,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    if let Some(s) = search
        && !s.query.is_empty()
        && s.hit_count > 0
    {
        return render_highlighted_text(markdown, s.query, s.active_match_index, false, pal);
    }

    let segments = split_markdown_preserving_tables(markdown);
    if segments.is_empty() {
        return div()
            .text_size(pal.fonts.sm)
            .text_color(pal.text_primary)
            .child(markdown.to_owned())
            .into_any_element();
    }

    let hl = global_highlighter();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .children(segments.into_iter().enumerate().map(|(seg_idx, seg)| match seg {
            MarkdownSegment::Prose(chunk) => render_selectable_markdown_chunk(
                app_state,
                &format!("ct-md-{key}-{seg_idx}"),
                chunk,
                pal.fonts.sm,
                pal.text_primary,
                relative(1.62),
                pal,
                locale,
            )
            .into_any_element(),
            MarkdownSegment::Table { headers, rows } => {
                let mut md = String::new();
                if !headers.is_empty() {
                    md.push_str("| ");
                    md.push_str(&headers.join(" | "));
                    md.push_str(" |\n| ");
                    md.push_str(
                        &headers
                            .iter()
                            .map(|_| "---")
                            .collect::<Vec<_>>()
                            .join(" | "),
                    );
                    md.push_str(" |\n");
                }
                for row in rows {
                    md.push_str("| ");
                    md.push_str(&row.join(" | "));
                    md.push_str(" |\n");
                }
                render_selectable_markdown_chunk(
                    app_state,
                    &format!("ct-tbl-{key}-{seg_idx}"),
                    md,
                    pal.fonts.sm,
                    pal.text_primary,
                    relative(1.62),
                    pal,
                    locale,
                )
                .into_any_element()
            }
            MarkdownSegment::CodeBlock { language, code } => render_treesitter_code_card(
                app_state,
                &format!("ct-cb-{key}-{seg_idx}"),
                &language,
                &code,
                hl,
                pal,
                locale,
            ),
        }))
        .into_any_element()
}

/// Renders a single semantic dialogue card matching the reference screenshot's aesthetic:
/// color-coded header (`思考过程` violet, `工具调用 输入` amber, `工具结果 输出` sky blue,
/// `助手回复` green, `用户输入` accent), tool + call_id pills, duration + local timestamp,
/// one-click copy, individual fold toggle, and rich Markdown or beautified JSON body.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_dialogue_block_card(
    app_state: &Entity<AppState>,
    block: &DialogueBlock,
    collapsed: bool,
    search: Option<BlockSearchHighlight<'_>>,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let title_color = block_title_color(block.kind, block.is_error, pal);
    let has_active_hit = search.is_some_and(|s| s.active_match_index.is_some());
    let hit_count = search.map_or(0, |s| s.hit_count);

    let time_meta = match block.duration_ms {
        Some(ms) if ms > 0 => format!(
            "{} · {}",
            format_duration_compact(ms),
            format_local_datetime(block.timestamp)
        ),
        _ => format_local_datetime(block.timestamp),
    };

    let border_color = if has_active_hit {
        Hsla::from(rgb(0xF59E0B)).opacity(0.85)
    } else if block.is_error {
        pal.danger.opacity(0.50)
    } else {
        pal.border_subtle
    };

    let card_bg = if block.is_error {
        pal.danger_soft
    } else {
        pal.bg_canvas
    };

    let st_copy = app_state.clone();
    let copy_body = block.content.clone();
    let st_toggle = app_state.clone();
    let toggle_key = block.block_key.clone();
    let toggle_id = ElementId::Name(format!("ct-blk-toggle-{}", block.block_key).into());
    let copy_id = ElementId::Name(format!("ct-blk-copy-{}", block.block_key).into());

    let header = h_flex()
        .id(toggle_id)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .gap_2()
        .items_center()
        .justify_between()
        .hover(|s| s.bg(pal.bg_row_hover.opacity(0.65)))
        .on_click(move |_, _, cx| {
            let k = toggle_key.clone();
            st_toggle.update(cx, |s, cx| {
                s.store.toggle_call_trace_block(k);
                cx.notify();
            });
        })
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(title_color)
                        .child(block.kind.primary_label(locale)),
                )
                .when_some(block.kind.sub_label(locale), |row, sub| {
                    row.child(
                        div()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.text_muted)
                            .child(sub),
                    )
                })
                .when(hit_count > 0, |row| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(Hsla::from(rgb(0xF59E0B)).opacity(if pal.is_dark { 0.24 } else { 0.18 }))
                            .text_size(pal.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(if pal.is_dark {
                                Hsla::from(rgb(0xFBBF24))
                            } else {
                                Hsla::from(rgb(0xB45309))
                            })
                            .child(match locale {
                                Locale::ZhCn => format!("{hit_count} 命中"),
                                Locale::EnUs => format!("{hit_count} hits"),
                            }),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .child(time_meta),
                )
                .child(
                    div()
                        .id(copy_id)
                        .cursor_pointer()
                        .p(px(3.0))
                        .rounded_sm()
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_body.clone()));
                            st_copy.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied block content", "已复制内容块"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(pal.icon(12.5))
                                .text_color(pal.text_muted),
                        )
                        .test_support(),
                )
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(pal.icon(13.0))
                    .text_color(pal.text_muted),
                ),
        )
        .test_support();

    let has_tool_pills = block.tool_name.is_some() || block.call_id.is_some();

    v_flex()
        .id(ElementId::Name(format!("ct-blk-card-{}", block.block_key).into()))
        .w_full()
        .min_w_0()
        .rounded_lg()
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .overflow_hidden()
        .child(header)
        .when(has_tool_pills && !collapsed, |card| {
            let st_cid = app_state.clone();
            let cid_opt = block.call_id.clone();
            card.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .pb_1p5()
                    .gap_1p5()
                    .flex_wrap()
                    .items_center()
                    .when_some(block.tool_name.clone(), |row, tname| {
                        row.child(
                            div()
                                .px_2()
                                .py(px(1.5))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(pal.text_primary)
                                .child(tname),
                        )
                    })
                    .when_some(cid_opt, |row, cid| {
                        let cid_copy = cid.clone();
                        let cid_elem_id =
                            ElementId::Name(format!("ct-blk-cid-{}", block.block_key).into());
                        row.child(
                            div()
                                .id(cid_elem_id)
                                .cursor_pointer()
                                .px_2()
                                .py(px(1.5))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .hover(|s| s.text_color(pal.text_primary))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        cid_copy.clone(),
                                    ));
                                    st_cid.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied call ID", "已复制调用 ID"),
                                            Some(cid_copy.clone()),
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(cid),
                        )
                    }),
            )
        })
        .when(!collapsed, |card| {
            card.child(render_block_body(app_state, block, search, locale, pal))
        })
        .test_support()
        .into_any_element()
}

fn render_block_body(
    app_state: &Entity<AppState>,
    block: &DialogueBlock,
    search: Option<BlockSearchHighlight<'_>>,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let ct = pal.code_theme;
    let search_hits_here = search.is_some_and(|s| !s.query.is_empty() && s.hit_count > 0);

    match block.kind {
        DialogueBlockKind::ToolCallInput => {
            let pretty = try_parse_json_structure(&block.content)
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or_else(|| block.content.clone());
            div()
                .w_full()
                .min_w_0()
                .px_3()
                .pb_3()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2p5()
                        .rounded_md()
                        .bg(ct.bg)
                        .border_1()
                        .border_color(ct.border)
                        .child(if search_hits_here {
                            let s = search.expect("checked");
                            render_highlighted_text(
                                &pretty,
                                s.query,
                                s.active_match_index,
                                true,
                                pal,
                            )
                        } else {
                            render_selectable_code_body_compact(
                                &format!("ct-tc-{}", block.block_key),
                                "json",
                                &pretty,
                                pal,
                            )
                        }),
                )
                .into_any_element()
        }
        DialogueBlockKind::ToolResultOutput | DialogueBlockKind::ExternalPayload => {
            let parsed_json = block
                .is_json
                .then(|| try_parse_json_structure(&block.content))
                .flatten();
            let (lang, display) = if let Some(val) = parsed_json {
                (
                    "json",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| block.content.clone()),
                )
            } else {
                let trimmed = block.content.trim_start();
                let l = if trimmed.starts_with("diff --git ")
                    || (trimmed.starts_with("--- ") && block.content.contains("\n+++ "))
                {
                    "diff"
                } else {
                    "text"
                };
                (l, block.content.clone())
            };
            div()
                .w_full()
                .min_w_0()
                .px_3()
                .pb_3()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_3()
                        .py_2p5()
                        .rounded_md()
                        .bg(ct.bg)
                        .border_1()
                        .border_color(ct.border)
                        .child(if search_hits_here {
                            let s = search.expect("checked");
                            render_highlighted_text(
                                &display,
                                s.query,
                                s.active_match_index,
                                true,
                                pal,
                            )
                        } else {
                            render_selectable_code_body_compact(
                                &format!("ct-tr-{}", block.block_key),
                                lang,
                                &display,
                                pal,
                            )
                        }),
                )
                .into_any_element()
        }
        DialogueBlockKind::ErrorNotice => div()
            .w_full()
            .min_w_0()
            .px_3()
            .pb_3()
            .child(if search_hits_here {
                let s = search.expect("checked");
                render_highlighted_text(&block.content, s.query, s.active_match_index, true, pal)
            } else {
                div()
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.xs)
                    .text_color(pal.danger)
                    .child(block.content.clone())
                    .into_any_element()
            })
            .into_any_element(),
        DialogueBlockKind::Thinking
        | DialogueBlockKind::AssistantReply
        | DialogueBlockKind::UserInput
        | DialogueBlockKind::SystemPrefix => div()
            .w_full()
            .min_w_0()
            .px_3()
            .pb_3()
            .child(render_markdown_or_highlighted(
                app_state,
                &block.block_key,
                &block.content,
                search,
                locale,
                pal,
            ))
            .into_any_element(),
    }
}

fn block_title_color(kind: DialogueBlockKind, is_error: bool, pal: &DesktopPalette) -> Hsla {
    if is_error {
        return pal.danger;
    }
    match kind {
        DialogueBlockKind::Thinking => {
            if pal.is_dark {
                Hsla::from(rgb(0xC084FC))
            } else {
                Hsla::from(rgb(0x7C3AED))
            }
        }
        DialogueBlockKind::ToolCallInput => {
            if pal.is_dark {
                Hsla::from(rgb(0xFBBF24))
            } else {
                Hsla::from(rgb(0xD97706))
            }
        }
        DialogueBlockKind::ToolResultOutput => {
            if pal.is_dark {
                Hsla::from(rgb(0x38BDF8))
            } else {
                Hsla::from(rgb(0x0284C7))
            }
        }
        DialogueBlockKind::AssistantReply => pal.success,
        DialogueBlockKind::UserInput => pal.accent,
        DialogueBlockKind::ErrorNotice => pal.danger,
        DialogueBlockKind::SystemPrefix | DialogueBlockKind::ExternalPayload => pal.text_secondary,
    }
}
