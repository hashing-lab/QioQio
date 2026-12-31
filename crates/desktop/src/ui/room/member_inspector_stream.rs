//! Scrollable conversation stream for one Room member inside the Right Dock Member Inspector.
//!
//! Directly reuses the main timeline's assistant turn, collapsible thinking disclosure,
//! collapsible tool group, syntax-highlighted code card, inline image lightbox, and user bubble
//! components so the Right Inspector matches normal conversations 1:1.

use std::collections::HashSet;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::domain::{
    MemberPrivateTurn, RoomConfig, ThinkingBlock, TimelineItem, TurnSegment, WorkLogEntry,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::empty_state;
use crate::ui::messages_timeline::{
    AssistantTurnRenderOptions, render_assistant_turn_with_options, render_simple_user_bubble,
    render_standalone_tool_step_row,
};

/// Full lossless projection of a public `AssistantTurn` authored by the inspected Room member.
pub(super) struct ProjectedPublicTurn {
    pub id: String,
    pub model_id: String,
    pub agent_backend: Option<AgentBackend>,
    pub task_worktree_id: Option<String>,
    pub thinking: Option<ThinkingBlock>,
    pub work_log: Vec<WorkLogEntry>,
    pub work_log_collapsed: bool,
    pub markdown: String,
    pub segments: Vec<TurnSegment>,
    pub is_streaming: bool,
    pub duration_ms: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
}

/// Extracts all public `AssistantTurn`s authored by `member_id` (or matching `handle`) from the
/// thread timeline without stripping segments, collapse state, or turn metadata.
pub(super) fn collect_public_member_turns(
    timeline: &[TimelineItem],
    member_id: &str,
    handle: &str,
) -> Vec<ProjectedPublicTurn> {
    let mut out = Vec::new();
    for item in timeline {
        let TimelineItem::AssistantTurn {
            id,
            model_id,
            agent_backend,
            participant: Some(tag),
            task_worktree_id,
            thinking,
            work_log,
            work_log_collapsed,
            markdown,
            segments,
            is_streaming,
            duration_ms,
            tokens_in,
            tokens_out,
            cached_tokens,
            cost_usd,
        } = item
        else {
            continue;
        };
        if tag.member_id != member_id && !tag.handle.eq_ignore_ascii_case(handle) {
            continue;
        }
        out.push(ProjectedPublicTurn {
            id: id.clone(),
            model_id: model_id.clone(),
            agent_backend: *agent_backend,
            task_worktree_id: task_worktree_id.clone(),
            thinking: thinking.clone(),
            work_log: work_log.clone(),
            work_log_collapsed: *work_log_collapsed,
            markdown: markdown.clone(),
            segments: segments.clone(),
            is_streaming: *is_streaming,
            duration_ms: *duration_ms,
            tokens_in: *tokens_in,
            tokens_out: *tokens_out,
            cached_tokens: *cached_tokens,
            cost_usd: *cost_usd,
        });
    }
    out
}

fn render_section_divider(label: &'static str, palette: &DesktopPalette) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_3()
        .py_1()
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
        .child(
            div()
                .flex_shrink_0()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_muted)
                .child(label),
        )
        .child(div().flex_1().h(px(1.0)).bg(palette.border_subtle))
        .into_any_element()
}

/// Renders the member's public room replies, private DM turns, mid-flight steers, and any
/// standalone live tools using the exact same chat widgets as normal conversations.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_member_trace_children(
    app_state: &Entity<AppState>,
    thread_id: &str,
    member_backend: AgentBackend,
    fallback_model_id: &str,
    room_config: Option<&RoomConfig>,
    public_turns: &[ProjectedPublicTurn],
    private_turns: &[MemberPrivateTurn],
    recent_tools: &[WorkLogEntry],
    expanded_process_folds: HashSet<String>,
    project_root: Option<&str>,
    expanded_wide: bool,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> Vec<AnyElement> {
    let mut rendered_tool_ids: HashSet<&str> = HashSet::new();
    let mut children: Vec<AnyElement> = Vec::new();
    let (max_img_w, max_img_h, max_bubble_w) = if expanded_wide {
        (560.0, 380.0, 600.0)
    } else {
        (360.0, 240.0, 340.0)
    };
    let turn_opts = AssistantTurnRenderOptions {
        id_prefix: "insp-",
        show_fork_action: false,
        max_image_w: max_img_w,
        max_image_h: max_img_h,
        expanded_process_folds: Some(expanded_process_folds),
    };

    if !public_turns.is_empty() && !private_turns.is_empty() {
        children.push(render_section_divider(
            tr(locale, "Room turns", "群内回复"),
            palette,
        ));
    }

    for turn in public_turns {
        for tool in &turn.work_log {
            rendered_tool_ids.insert(tool.id.as_str());
        }
        children.push(
            v_flex()
                .id(ElementId::Name(format!("room-insp-pub-{}", turn.id).into()))
                .w_full()
                .min_w_0()
                .child(render_assistant_turn_with_options(
                    app_state,
                    &turn.id,
                    &turn.model_id,
                    turn.agent_backend.or(Some(member_backend)),
                    None,
                    turn.task_worktree_id.as_deref(),
                    Some(thread_id),
                    room_config,
                    turn.thinking.clone(),
                    turn.work_log.clone(),
                    turn.work_log_collapsed,
                    &turn.markdown,
                    turn.segments.clone(),
                    project_root,
                    turn.is_streaming,
                    false,
                    turn.duration_ms,
                    turn.tokens_in,
                    turn.tokens_out,
                    turn.cached_tokens,
                    turn.cost_usd,
                    0,
                    false,
                    highlighter,
                    palette,
                    locale,
                    turn_opts.clone(),
                ))
                .test_support()
                .into_any_element(),
        );
    }

    if !public_turns.is_empty() && !private_turns.is_empty() {
        children.push(render_section_divider(
            tr(locale, "Private chat", "私聊"),
            palette,
        ));
    }

    for dm in private_turns {
        for tool in &dm.tools {
            rendered_tool_ids.insert(tool.id.as_str());
        }
        if dm.is_steer_note {
            children.push(
                div()
                    .id(ElementId::Name(format!("room-insp-steer-{}", dm.id).into()))
                    .w_full()
                    .child(render_simple_user_bubble(
                        app_state,
                        &dm.id,
                        &dm.user_prompt,
                        &dm.timestamp,
                        Some((tr(locale, "Mid-flight steer", "中途纠偏"), true)),
                        max_bubble_w,
                        palette,
                        locale,
                    ))
                    .test_support()
                    .into_any_element(),
            );
            continue;
        }

        let mut block = v_flex()
            .id(ElementId::Name(format!("room-insp-dm-{}", dm.id).into()))
            .w_full()
            .min_w_0()
            .gap_3();

        if !dm.user_prompt.trim().is_empty() {
            block = block.child(render_simple_user_bubble(
                app_state,
                &dm.id,
                &dm.user_prompt,
                &dm.timestamp,
                None,
                max_bubble_w,
                palette,
                locale,
            ));
        }

        let thinking_block = (!dm.thinking.trim().is_empty()).then(|| ThinkingBlock {
            text: dm.thinking.clone(),
            duration_ms: dm.thinking_duration_ms,
            expanded: dm.thinking_expanded,
            is_active: dm.thinking_active,
        });
        let effective_model = if dm.model_id.trim().is_empty() {
            fallback_model_id
        } else {
            dm.model_id.as_str()
        };
        let has_assistant_content = dm.is_streaming
            || thinking_block.is_some()
            || !dm.tools.is_empty()
            || !dm.markdown.trim().is_empty()
            || !dm.segments.is_empty();

        if has_assistant_content {
            block = block.child(render_assistant_turn_with_options(
                app_state,
                &dm.id,
                effective_model,
                Some(member_backend),
                None,
                None,
                Some(thread_id),
                room_config,
                thinking_block,
                dm.tools.clone(),
                dm.work_log_collapsed,
                &dm.markdown,
                dm.segments.clone(),
                project_root,
                dm.is_streaming,
                false,
                dm.duration_ms,
                dm.tokens_in,
                dm.tokens_out,
                0,
                0.0,
                0,
                false,
                highlighter,
                palette,
                locale,
                turn_opts.clone(),
            ));
        }

        if let Some(ref err) = dm.error {
            block = block.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(palette.danger_soft)
                    .border_1()
                    .border_color(palette.danger.opacity(0.35))
                    .text_size(palette.fonts.sm)
                    .text_color(palette.danger)
                    .child(err.clone()),
            );
        }

        children.push(block.test_support().into_any_element());
    }

    // Standalone live tools not yet bound to a turn (e.g. live tool step before turn projection
    // or headless test fixtures). Rendered with the main timeline's sleek step row style while
    // preserving the `room-insp-tool-<id>` ElementId.
    let standalone: Vec<&WorkLogEntry> = recent_tools
        .iter()
        .rev()
        .filter(|tool| !rendered_tool_ids.contains(tool.id.as_str()))
        .collect();
    if !standalone.is_empty() {
        children.push(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(2.0))
                .children(standalone.into_iter().map(|tool| {
                    render_standalone_tool_step_row(
                        app_state,
                        "standalone",
                        tool.clone(),
                        format!("room-insp-tool-{}", tool.id),
                        palette,
                        locale,
                    )
                }))
                .into_any_element(),
        );
    }

    if children.is_empty() {
        children.push(
            empty_state(tr(
                locale,
                "No messages yet. Start a private chat below.",
                "暂无对话记录，可直接在下方与该成员私聊。",
            ))
            .into_any_element(),
        );
    }

    children
}
