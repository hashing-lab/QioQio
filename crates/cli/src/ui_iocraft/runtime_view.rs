//! Fullscreen split-pane layout assembly and async `UiEvent` driver for `iocraft`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use iocraft::prelude::*;

use crate::ui_core::{
    ComposerCore, ExpandableOutputKind, NoticeLevel, OutputDrawerState, SemanticBlock,
    StreamingDelta, TurnPhase, UiEvent, UiViewSnapshot,
};
use crate::ui_iocraft::approval_view::{
    ApprovalCardState, AskUserCardState, ConfirmCardState, render_approval_card,
    render_ask_user_card, render_confirm_card,
};
use crate::ui_iocraft::blocks::{
    ActiveToolEntry, LiveStreamView, render_detailed_transcript_bar, render_live_stream_element,
};
use crate::ui_iocraft::composer_view::{MAX_POPUP_VISIBLE, render_composer_element};
use crate::ui_iocraft::drawer_view::render_output_drawer_with_overhead;
use crate::ui_iocraft::hud::{hud_line_count, render_hud_bar_with_state};
use crate::ui_iocraft::transcript_view::{
    TranscriptBuffer, TranscriptPane, render_block_to_canvas, render_block_to_canvas_with_options,
};
use crate::ui_iocraft::InlineUiState;

/// Renders the fullscreen split-pane layout:
/// upper virtualized scrollable [`TranscriptPane`] (`flex_grow: 1`) +
/// permanently bottom-docked Composer & `claude-hud` viewport.
#[allow(clippy::too_many_arguments)]
pub fn render_fullscreen_chat_layout(
    transcript: &TranscriptBuffer,
    viewport_rows_out: Option<Arc<AtomicUsize>>,
    live: &LiveStreamView,
    drawer: Option<&OutputDrawerState>,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
    term_rows: usize,
) -> AnyElement<'static> {
    let w = width.max(24);
    let h = term_rows.max(12);
    let bottom_el = render_bottom_viewport_with_drawer(
        live, drawer, approval, ask_user, confirm, composer, snapshot, local_hint, w, h,
    );
    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32, height: h as u32) {
            TranscriptPane(
                canvases: transcript.canvases_snapshot(),
                scroll_from_bottom: transcript.scroll_from_bottom(),
                selection: transcript.selection(),
                viewport_rows_out: viewport_rows_out,
            )
            #(bottom_el)
        }
    }
    .into_any()
}

/// Renders the fixed-order bottom dynamic viewport (drawer closed/omitted).
#[allow(clippy::too_many_arguments)]
pub fn render_bottom_viewport(
    live: &LiveStreamView,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
) -> AnyElement<'static> {
    render_bottom_viewport_with_drawer(
        live, None, approval, ask_user, confirm, composer, snapshot, local_hint, width, 40,
    )
}

pub(super) fn composer_extra_rows(composer: &ComposerCore) -> usize {
    let draft_extra = composer.text().split('\n').count().saturating_sub(1);
    let popup_rows = composer
        .popup()
        .map(|p| p.items.len().min(MAX_POPUP_VISIBLE).saturating_add(1))
        .unwrap_or(0);
    draft_extra.saturating_add(popup_rows)
}

/// Renders the fixed-order bottom dynamic viewport:
/// `[Live streaming output] -> [Inline Ctrl+O output drawer (when open)] ->
/// [Inline approval/prompt bar (when active)] ->
/// [/ or @ completion popup (above composer)] ->
/// [Bottom-anchored Composer] -> [claude-hud multi-line live HUD]`.
#[allow(clippy::too_many_arguments)]
pub fn render_bottom_viewport_with_drawer(
    live: &LiveStreamView,
    drawer: Option<&OutputDrawerState>,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
    term_rows: usize,
) -> AnyElement<'static> {
    let w = width.max(24);
    let live_el = render_live_stream_element(live, w);
    let is_busy = !matches!(live.turn_phase, TurnPhase::Idle);
    let drawer_open = drawer.is_some_and(OutputDrawerState::is_open);
    let extra_rows = composer_extra_rows(composer)
        .saturating_add(usize::from(local_hint.is_some()))
        .saturating_add(hud_line_count(snapshot).saturating_sub(1));
    let drawer_el =
        drawer.and_then(|d| render_output_drawer_with_overhead(d, w, term_rows, extra_rows));

    let modal_el: Option<AnyElement<'static>> = if let Some(card) = approval {
        Some(render_approval_card(card, w))
    } else if let Some(card) = ask_user {
        Some(render_ask_user_card(card, w))
    } else {
        confirm.map(|card| render_confirm_card(card, w))
    };

    let composer_el = render_composer_element(composer, w, local_hint, is_busy);
    let detail_bar_el = (live.detailed_transcript && !drawer_open)
        .then(|| render_detailed_transcript_bar(live.expandable_count, w));
    let hud_el = render_hud_bar_with_state(
        snapshot,
        drawer_open || live.detailed_transcript,
        live.spinner_tick,
        snapshot.session_elapsed_secs,
        w,
    );

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            #(live_el)
            #(drawer_el)
            #(modal_el)
            #(detail_bar_el)
            #(composer_el)
            #(hud_el)
        }
    }
    .into_any()
}

fn clear_streaming_preview(live: &mut LiveStreamView, thinking_started: &mut Option<Instant>) {
    *thinking_started = None;
    live.thinking_elapsed_ms = 0;
    live.thinking_text.clear();
    live.streaming_markdown.clear();
    live.active_tools.clear();
}

pub(super) async fn apply_ui_event(
    ev: UiEvent,
    ui_state: &mut State<InlineUiState>,
    stdout: &StdoutHandle,
    width_atomic: &AtomicUsize,
    thinking_started: &mut Option<Instant>,
) -> bool {
    let w = width_atomic.load(Ordering::Relaxed).max(24);
    match ev {
        UiEvent::CommitBlock(block) => {
            let (expanded, full_tool_output) = {
                let mut st = ui_state.write();
                match &block {
                    SemanticBlock::ThinkingBlock { .. } => {
                        st.live.thinking_text.clear();
                        *thinking_started = None;
                    }
                    SemanticBlock::AssistantMarkdownBlock { markdown_raw } => {
                        st.live.streaming_markdown.clear();
                        st.last_assistant_markdown = Some(markdown_raw.clone());
                    }
                    SemanticBlock::ToolCallBlock { call_id, .. } => {
                        st.live.active_tools.retain(|t| t.call_id != *call_id);
                        st.live.last_tool_block = Some(block.clone());
                    }
                    _ => {}
                }
                (
                    st.transcript.is_expanded(),
                    st.transcript.full_tool_output_for(&block),
                )
            };
            let cw = TranscriptBuffer::content_width(w);
            let block_for_render = block.clone();
            let canvas = tokio::task::spawn_blocking(move || {
                Arc::new(render_block_to_canvas_with_options(
                    &block_for_render,
                    cw,
                    expanded,
                    full_tool_output.as_deref(),
                ))
            })
            .await
            .ok();
            if let Some(canvas) = canvas {
                let mut st = ui_state.write();
                st.transcript.push_rendered(block, canvas, w);
                st.live.expandable_count = st.transcript.expandable_block_count();
            }
            false
        }
        UiEvent::OutputExpandable(entry) => {
            let mut st = ui_state.write();
            if entry.kind == ExpandableOutputKind::ToolCall {
                st.transcript
                    .record_full_tool_output(entry.id.clone(), entry.full_content.clone());
            }
            st.drawer.push(entry);
            false
        }
        UiEvent::StreamingDelta(delta) => {
            let mut st = ui_state.write();
            match delta {
                StreamingDelta::ThinkingDelta(chunk) => {
                    thinking_started.get_or_insert_with(Instant::now);
                    st.live.thinking_text.push_str(&chunk);
                }
                StreamingDelta::TextDelta(chunk) => {
                    st.live.streaming_markdown.push_str(&chunk);
                }
                StreamingDelta::ToolCallProgress {
                    call_id,
                    tool_name,
                    concise_title,
                } => {
                    if let Some(existing) = st.live.active_tools.iter_mut().find(|t| t.call_id == call_id)
                    {
                        existing.concise_title = concise_title;
                    } else {
                        st.live.active_tools.push(ActiveToolEntry {
                            call_id,
                            tool_name,
                            concise_title,
                        });
                    }
                }
            }
            false
        }
        UiEvent::ClearStreamingPreview => {
            clear_streaming_preview(&mut ui_state.write().live, thinking_started);
            false
        }
        UiEvent::TurnPhase(phase) => {
            let mut st = ui_state.write();
            st.live.turn_phase = phase;
            match phase {
                TurnPhase::Thinking => {
                    thinking_started.get_or_insert_with(Instant::now);
                }
                TurnPhase::Idle => {
                    clear_streaming_preview(&mut st.live, thinking_started);
                }
                _ => {}
            }
            false
        }
        UiEvent::ApprovalRequested(prompt) => {
            let notif = crate::interactive::clipboard_notify::format_osc9_and_bell(
                "qioqio-harness",
                &format!("Approval required: {}", prompt.tool_name),
            );
            ui_state.write().approval = Some(ApprovalCardState::new(prompt));
            stdout.print(notif);
            false
        }
        UiEvent::ApprovalResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.approval.as_ref().is_some_and(|a| a.prompt.id == id) {
                st.approval = None;
            }
            false
        }
        UiEvent::AskUser(prompt) => {
            ui_state.write().ask_user = Some(AskUserCardState::new(prompt));
            false
        }
        UiEvent::AskUserResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.ask_user.as_ref().is_some_and(|a| a.prompt.id == id) {
                st.ask_user = None;
            }
            false
        }
        UiEvent::ConfirmRequested(prompt) => {
            ui_state.write().confirm = Some(ConfirmCardState::new(prompt));
            false
        }
        UiEvent::ConfirmResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.confirm.as_ref().is_some_and(|c| c.prompt.id == id) {
                st.confirm = None;
            }
            false
        }
        UiEvent::HistoryReset => {
            let notice = SemanticBlock::SystemNoticeBlock {
                level: NoticeLevel::Info,
                message: "session reset".to_owned(),
            };
            let cw = TranscriptBuffer::content_width(w);
            let canvas = Arc::new(render_block_to_canvas(&notice, cw));
            let mut st = ui_state.write();
            st.live = LiveStreamView::default();
            *thinking_started = None;
            st.drawer.clear();
            st.transcript.clear();
            st.transcript.push_rendered(notice, canvas, w);
            false
        }
        UiEvent::Shutdown => {
            ui_state.write().should_exit = true;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_iocraft::theme::render_element_to_plain;

    #[test]
    fn clearing_streaming_preview_removes_all_rendered_content() {
        let mut live = LiveStreamView {
            turn_phase: TurnPhase::Streaming,
            thinking_elapsed_ms: 20,
            thinking_text: "reasoning fragment".to_owned(),
            streaming_markdown: "assistant fragment".to_owned(),
            active_tools: vec![ActiveToolEntry {
                call_id: "read-1".to_owned(),
                tool_name: "read".to_owned(),
                concise_title: "Read records.json".to_owned(),
            }],
            detailed_transcript: true,
            ..LiveStreamView::default()
        };
        let mut started = Some(Instant::now());
        let width = 72;
        let before = render_element_to_plain(&mut render_live_stream_element(&live, width), width);
        let fragments = [
            "reasoning fragment",
            "assistant fragment",
            "Read(records.json)",
        ];
        for fragment in fragments {
            assert!(before.contains(fragment), "{before}");
        }

        clear_streaming_preview(&mut live, &mut started);

        let after = render_element_to_plain(&mut render_live_stream_element(&live, width), width);
        for fragment in fragments {
            assert!(!after.contains(fragment), "{after}");
        }
        assert!(started.is_none());
        assert_eq!(live.thinking_elapsed_ms, 0);
        assert_eq!(live.turn_phase, TurnPhase::Streaming);
        assert!(live.detailed_transcript);
    }
}
