//! Scrollable internal thinking trace, tool log, public room turn projection, and private DM
//! stream rendered inside the Right Dock Member Inspector.

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, div, px,
};

use crate::domain::{
    MemberPrivateTurn, TimelineItem, ToolStatus, TurnSegment, WorkLogEntry,
};
use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::{AppState, sanitize_thinking_text};
use crate::theme::DesktopPalette;
use crate::ui::controls::{empty_state, inline_label, style_surface_card};
use crate::ui::messages_timeline::inline_image::{
    canonical_dedup_key, collect_markdown_image_paths, extract_tool_result_image,
    render_inline_image_card, resolve_inline_image_path,
};
use crate::ui::messages_timeline::render_selectable_markdown_chunk_with_citations;

/// Projected public turn belonging to the inspected Room member.
pub(super) struct ProjectedMemberTurn {
    pub id: String,
    pub thinking_blocks: Vec<(String, u64, bool)>,
    pub tools: Vec<WorkLogEntry>,
    pub markdown: String,
    pub is_streaming: bool,
}

/// Extracts all public `AssistantTurn`s authored by `member_id` (or matching `handle`) from the
/// thread timeline so the Right Inspector exposes full internal reasoning and tool details.
pub(super) fn collect_public_member_turns(
    timeline: &[TimelineItem],
    member_id: &str,
    handle: &str,
) -> Vec<ProjectedMemberTurn> {
    let mut out = Vec::new();
    for item in timeline {
        let TimelineItem::AssistantTurn {
            id,
            participant: Some(tag),
            thinking,
            work_log,
            markdown,
            segments,
            is_streaming,
            ..
        } = item
        else {
            continue;
        };
        if tag.member_id != member_id && !tag.handle.eq_ignore_ascii_case(handle) {
            continue;
        }
        let mut thinking_blocks = Vec::new();
        for seg in segments {
            if let TurnSegment::Thinking(tb) = seg {
                let clean = sanitize_thinking_text(&tb.text).trim().to_owned();
                if !clean.is_empty() {
                    thinking_blocks.push((clean, tb.duration_ms, tb.is_active));
                }
            }
        }
        if thinking_blocks.is_empty()
            && let Some(tb) = thinking
        {
            let clean = sanitize_thinking_text(&tb.text).trim().to_owned();
            if !clean.is_empty() {
                thinking_blocks.push((clean, tb.duration_ms, tb.is_active));
            }
        }
        out.push(ProjectedMemberTurn {
            id: id.clone(),
            thinking_blocks,
            tools: work_log.clone(),
            markdown: markdown.clone(),
            is_streaming: *is_streaming,
        });
    }
    out
}

pub(super) fn render_tool_log_row(
    entry: &WorkLogEntry,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let (icon, color) = match entry.status {
        ToolStatus::Running => (LucideIcon::Activity, palette.status_running),
        ToolStatus::Success => (LucideIcon::CircleCheck, palette.success),
        ToolStatus::Failed => (LucideIcon::CircleAlert, palette.danger),
        ToolStatus::Cancelled | ToolStatus::Unconfirmed => (LucideIcon::CirclePause, palette.text_muted),
    };
    let duration_badge = (entry.duration_ms > 0).then(|| {
        if entry.duration_ms >= 1000 {
            format!("{:.1}s", entry.duration_ms as f64 / 1000.0)
        } else {
            format!("{}ms", entry.duration_ms)
        }
    });
    let output_preview = entry.summary.trim().is_empty().then(|| {
        let trimmed = entry.detail_output.trim();
        (!trimmed.is_empty()).then(|| {
            let mut s: String = trimmed.chars().take(180).collect();
            if trimmed.chars().count() > 180 {
                s.push('…');
            }
            s
        })
    }).flatten();

    style_surface_card(
        v_flex()
            .id(ElementId::Name(format!("room-insp-tool-{}", entry.id).into()))
            .w_full()
            .min_w_0()
            .px_2p5()
            .py_1p5()
            .gap_1(),
        palette,
    )
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .child(Icon::new(icon).size(palette.icon(12.0)).text_color(color))
                    .child(
                        inline_label(entry.title.clone(), palette.fonts.xs, palette)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .when_some(duration_badge, |row, dur| {
                        row.child(
                            div()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(dur),
                        )
                    })
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(color)
                            .child(entry.status.label_for(locale)),
                    ),
            ),
    )
    .when(!entry.target.trim().is_empty(), |card| {
        card.child(
            div()
                .w_full()
                .min_w_0()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_secondary)
                .truncate()
                .child(entry.target.clone()),
        )
    })
    .when(!entry.summary.trim().is_empty(), |card| {
        card.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(entry.summary.clone()),
        )
    })
    .when_some(output_preview, |card, preview| {
        card.child(
            div()
                .w_full()
                .min_w_0()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(preview),
        )
    })
    .test_support()
    .into_any_element()
}

fn render_thinking_card(
    id: String,
    text: &str,
    duration_ms: u64,
    active: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let header = if active {
        tr(locale, "Thinking…", "内部思考中…").to_owned()
    } else if duration_ms > 0 {
        let secs = if duration_ms >= 1000 {
            format!("{:.1}s", duration_ms as f64 / 1000.0)
        } else {
            format!("{duration_ms}ms")
        };
        match locale {
            Locale::EnUs => format!("Internal thinking · {secs}"),
            Locale::ZhCn => format!("内部思考过程 · {secs}"),
        }
    } else {
        tr(locale, "Internal thinking", "内部思考过程").to_owned()
    };

    v_flex()
        .id(ElementId::Name(id.into()))
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_2()
        .gap_1()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_surface)
        .border_1()
        .border_color(if active {
            palette.accent
        } else {
            palette.border_subtle
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(LucideIcon::Sparkles)
                        .size(palette.icon(11.0))
                        .text_color(if active {
                            palette.accent
                        } else {
                            palette.text_muted
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .child(header),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_secondary)
                .child(text.to_owned()),
        )
        .test_support()
        .into_any_element()
}

fn render_scope_pill(label: &'static str, highlight: bool, palette: &DesktopPalette) -> AnyElement {
    div()
        .px_1p5()
        .py(px(1.0))
        .rounded(palette.controls.radius_sm)
        .bg(if highlight {
            palette.accent_soft
        } else {
            palette.bg_surface
        })
        .border_1()
        .border_color(if highlight {
            palette.accent
        } else {
            palette.border_subtle
        })
        .text_size(palette.fonts.micro)
        .font_weight(FontWeight::MEDIUM)
        .text_color(if highlight {
            palette.accent
        } else {
            palette.text_muted
        })
        .child(label)
        .into_any_element()
}

fn render_inspector_markdown_with_images(
    app_state: &Entity<AppState>,
    id_prefix: &str,
    markdown: &str,
    project_root: Option<&str>,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let segments = split_markdown_preserving_tables(markdown.trim());
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .children(segments.into_iter().enumerate().map(|(idx, seg)| match seg {
            MarkdownSegment::Image { alt, src } => render_inline_image_card(
                app_state,
                format!("{id_prefix}-img-{idx}"),
                &alt,
                &src,
                project_root,
                320.0,
                220.0,
                palette,
                locale,
            ),
            MarkdownSegment::CodeBlock { language, code } => {
                let fenced = format!("```{language}\n{code}\n```");
                render_selectable_markdown_chunk_with_citations(
                    app_state,
                    &format!("{id_prefix}-code-{idx}"),
                    fenced,
                    0,
                    palette.fonts.xs,
                    palette.text_primary,
                    gpui_kit::relative(1.55),
                    palette,
                    locale,
                )
                .into_any_element()
            }
            MarkdownSegment::Prose(chunk) => render_selectable_markdown_chunk_with_citations(
                app_state,
                &format!("{id_prefix}-md-{idx}"),
                chunk,
                0,
                palette.fonts.xs,
                palette.text_primary,
                gpui_kit::relative(1.55),
                palette,
                locale,
            )
            .into_any_element(),
            MarkdownSegment::Table { .. } => div().into_any_element(),
        }))
        .into_any_element()
}

/// Renders the full vertical trace stream for one Room member:
/// - Public room turns authored by this member (showing full internal thinking + tools + reply)
/// - Private DM & steer turns (never shown in the main public room timeline)
/// - Any standalone `recent_tools` entries not yet bound to a turn
pub(super) fn render_member_trace_children(
    app_state: &Entity<AppState>,
    public_turns: &[ProjectedMemberTurn],
    private_turns: &[MemberPrivateTurn],
    recent_tools: &[WorkLogEntry],
    project_root: Option<&str>,
    palette: &DesktopPalette,
    locale: Locale,
) -> Vec<AnyElement> {
    let mut rendered_tool_ids: HashSet<&str> = HashSet::new();
    let mut children: Vec<AnyElement> = Vec::new();

    for turn in public_turns {
        for tool in &turn.tools {
            rendered_tool_ids.insert(tool.id.as_str());
        }
        let mut card = v_flex()
            .id(ElementId::Name(format!("room-insp-pub-{}", turn.id).into()))
            .w_full()
            .min_w_0()
            .gap_1p5()
            .pb_2()
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(render_scope_pill(
                        tr(locale, "Room", "群内回合"),
                        false,
                        palette,
                    ))
                    .when(turn.is_streaming, |row| {
                        row.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.status_running)
                                .child(tr(locale, "Running…", "执行中…")),
                        )
                    }),
            );

        for (idx, (think_text, dur_ms, active)) in turn.thinking_blocks.iter().enumerate() {
            card = card.child(render_thinking_card(
                format!("room-insp-think-{}-{idx}", turn.id),
                think_text,
                *dur_ms,
                *active,
                palette,
                locale,
            ));
        }
        let pub_md_images = collect_markdown_image_paths(&turn.markdown, project_root);
        for tool in &turn.tools {
            card = card.child(render_tool_log_row(tool, palette, locale));
            if let Some(img_meta) = extract_tool_result_image(tool) {
                let dedup = resolve_inline_image_path(&img_meta.path, project_root)
                    .map(|p| canonical_dedup_key(&p))
                    .unwrap_or_else(|| std::path::PathBuf::from(&img_meta.path));
                if !pub_md_images.contains(&dedup) {
                    let caption = img_meta
                        .caption
                        .unwrap_or_else(|| tr(locale, "Screenshot", "截图").to_owned());
                    card = card.child(render_inline_image_card(
                        app_state,
                        format!("room-insp-pub-timg-{}-{}", turn.id, tool.id),
                        &caption,
                        &img_meta.path,
                        project_root,
                        320.0,
                        220.0,
                        palette,
                        locale,
                    ));
                }
            }
        }
        if !turn.markdown.trim().is_empty() {
            card = card.child(render_inspector_markdown_with_images(
                app_state,
                &format!("room-insp-pub-{}", turn.id),
                &turn.markdown,
                project_root,
                palette,
                locale,
            ));
        }
        children.push(card.test_support().into_any_element());
    }

    for dm in private_turns {
        for tool in &dm.tools {
            rendered_tool_ids.insert(tool.id.as_str());
        }
        if dm.is_steer_note {
            children.push(
                h_flex()
                    .id(ElementId::Name(format!("room-insp-steer-{}", dm.id).into()))
                    .w_full()
                    .justify_end()
                    .child(
                        v_flex()
                            .max_w(px(280.0))
                            .px_2p5()
                            .py_1p5()
                            .gap_0p5()
                            .rounded_lg()
                            .bg(palette.warning_soft)
                            .border_1()
                            .border_color(palette.warning)
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.warning)
                                    .child(tr(locale, "Mid-flight Steer", "中途纠偏")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_primary)
                                    .child(dm.user_prompt.clone()),
                            ),
                    )
                    .test_support()
                    .into_any_element(),
            );
            continue;
        }

        let mut block = v_flex()
            .id(ElementId::Name(format!("room-insp-dm-{}", dm.id).into()))
            .w_full()
            .min_w_0()
            .gap_1p5()
            .pb_2()
            .border_b_1()
            .border_color(palette.border_subtle);

        if !dm.user_prompt.trim().is_empty() {
            block = block.child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        v_flex()
                            .max_w(px(280.0))
                            .px_3()
                            .py_1p5()
                            .gap_0p5()
                            .rounded_xl()
                            .bg(palette.bg_message_user)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(render_scope_pill(
                                        tr(locale, "Private", "私聊"),
                                        true,
                                        palette,
                                    ))
                                    .when(!dm.timestamp.is_empty(), |r| {
                                        r.child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(dm.timestamp.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_primary)
                                    .child(dm.user_prompt.clone()),
                            ),
                    ),
            );
        }

        let clean_think = sanitize_thinking_text(&dm.thinking).trim().to_owned();
        if !clean_think.is_empty() {
            block = block.child(render_thinking_card(
                format!("room-insp-dm-think-{}", dm.id),
                &clean_think,
                dm.thinking_duration_ms,
                dm.thinking_active,
                palette,
                locale,
            ));
        }

        let dm_md_images = collect_markdown_image_paths(&dm.markdown, project_root);
        for tool in &dm.tools {
            block = block.child(render_tool_log_row(tool, palette, locale));
            if let Some(img_meta) = extract_tool_result_image(tool) {
                let dedup = resolve_inline_image_path(&img_meta.path, project_root)
                    .map(|p| canonical_dedup_key(&p))
                    .unwrap_or_else(|| std::path::PathBuf::from(&img_meta.path));
                if !dm_md_images.contains(&dedup) {
                    let caption = img_meta
                        .caption
                        .unwrap_or_else(|| tr(locale, "Screenshot", "截图").to_owned());
                    block = block.child(render_inline_image_card(
                        app_state,
                        format!("room-insp-dm-timg-{}-{}", dm.id, tool.id),
                        &caption,
                        &img_meta.path,
                        project_root,
                        320.0,
                        220.0,
                        palette,
                        locale,
                    ));
                }
            }
        }

        if dm.is_streaming && dm.markdown.trim().is_empty() && clean_think.is_empty() {
            block = block.child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(tr(locale, "Thinking…", "思考中…")),
            );
        }

        if !dm.markdown.trim().is_empty() {
            block = block.child(render_inspector_markdown_with_images(
                app_state,
                &format!("room-insp-dm-{}", dm.id),
                &dm.markdown,
                project_root,
                palette,
                locale,
            ));
        }

        if let Some(ref err) = dm.error {
            block = block.child(
                div()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded(palette.controls.radius_md)
                    .bg(palette.danger_soft)
                    .text_size(palette.fonts.xs)
                    .text_color(palette.danger)
                    .child(err.clone()),
            );
        }

        children.push(block.test_support().into_any_element());
    }

    // Preserve any standalone recent_tools not yet bound to a turn (e.g. live streaming tool before
    // turn projection or headless test fixtures).
    for tool in recent_tools.iter().rev() {
        if !rendered_tool_ids.contains(tool.id.as_str()) {
            children.push(render_tool_log_row(tool, palette, locale));
        }
    }

    if children.is_empty() {
        children.push(
            empty_state(tr(
                locale,
                "No thinking, tool calls, or private messages yet. Start a private chat below.",
                "暂无思考过程、工具调用或私聊记录，可直接在下方与该成员私聊。",
            ))
            .into_any_element(),
        );
    }

    children
}
