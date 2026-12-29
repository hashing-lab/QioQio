//! Event-envelope ingestion, `UiController::spawn` bridge loop, and `claude-hud`
//! activity trackers for [`super::controller`].

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use anyhow::Result;
use qioqio_core::{EventEnvelope, EventId, LlmStreamChunk, ModelStreamUpdate};
use tokio::sync::{mpsc, watch};

use crate::interactive::controller::{ControllerEvent, InteractiveSessionController};
use crate::interactive::hitl::HitlUiRequest;
use crate::ui_core::controller::{BridgeState, UiControllerSession};
use crate::ui_core::output_drawer::{ExpandableOutputEntry, ExpandableOutputKind};
use crate::ui_core::paste_pool::PastePool;
use crate::ui_core::protocol::{
    DEFAULT_CONTEXT_WINDOW_TOKENS, HudSubagentActivity, HudToolActivity, StreamingDelta, TurnPhase,
    UiAction, UiEvent, UiViewSnapshot,
};
use crate::ui_core::semantic_blocks::{SemanticBlock, ToolCallAggregator, concise_tool_title};

#[derive(Default)]
pub(super) struct ModelPreview {
    request_id: Option<EventId>,
    tools: HashMap<usize, ToolPreview>,
    emitted: bool,
    suppress_until_idle: bool,
    cancelled: bool,
}

#[derive(Default)]
struct ToolPreview {
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl ModelPreview {
    fn finish(&mut self) -> bool {
        self.request_id = None;
        self.tools.clear();
        std::mem::take(&mut self.emitted)
    }

    pub(super) fn cancel(&mut self) {
        self.finish();
        self.cancelled = true;
    }

    fn project(&mut self, delta: LlmStreamChunk) -> Option<StreamingDelta> {
        if self.cancelled || self.suppress_until_idle {
            return None;
        }

        let delta = match delta {
            LlmStreamChunk::TextDelta(text) if !text.is_empty() => StreamingDelta::TextDelta(text),
            LlmStreamChunk::ReasoningDelta(text) if !text.is_empty() => {
                StreamingDelta::ThinkingDelta(text)
            }
            LlmStreamChunk::ToolCallDelta {
                index,
                call_id,
                name,
                arguments_delta,
            } => {
                let tool = self.tools.entry(index).or_default();
                if call_id.is_some() {
                    tool.call_id = call_id;
                }
                if name.is_some() {
                    tool.name = name;
                }
                tool.arguments.push_str(&arguments_delta);
                let tool_name = tool.name.as_ref()?.clone();
                let concise_title = serde_json::from_str(&tool.arguments).map_or_else(
                    |_| tool_name.clone(),
                    |args| concise_tool_title(&tool_name, &args),
                );
                StreamingDelta::ToolCallProgress {
                    call_id: tool.call_id.as_ref()?.clone(),
                    tool_name,
                    concise_title,
                }
            }
            _ => return None,
        };
        self.emitted = true;
        Some(delta)
    }
}

impl BridgeState {
    pub(super) fn handle_model_stream(&mut self, request_id: &EventId, update: ModelStreamUpdate) {
        if self.model_preview.request_id.as_ref() != Some(request_id) {
            return;
        }
        match update {
            ModelStreamUpdate::Delta(delta) => {
                if let Some(delta) = self.model_preview.project(delta) {
                    self.emit(UiEvent::StreamingDelta(delta));
                }
            }
            ModelStreamUpdate::Reset { reason } => {
                self.model_preview.tools.clear();
                // Keep `suppress_until_idle = false` so the replacement retry/fallback
                // attempt streams live into the cleared preview area.
                if std::mem::take(&mut self.model_preview.emitted) {
                    self.emit(UiEvent::ClearStreamingPreview);
                }
                if !reason.trim().is_empty() {
                    self.emit_notice(crate::ui_core::protocol::NoticeLevel::Info, reason);
                }
            }
            ModelStreamUpdate::Discard => {
                self.model_preview.tools.clear();
                // A provider retry can reuse this request ID. After a visible
                // attempt is discarded, show only validated blocks for this turn.
                if std::mem::take(&mut self.model_preview.emitted) {
                    self.model_preview.suppress_until_idle = true;
                    self.emit(UiEvent::ClearStreamingPreview);
                }
            }
        }
    }

    pub(super) fn handle_observed_event(&mut self, env: &EventEnvelope) {
        self.snapshot.session_elapsed_secs = self.session_started.elapsed().as_secs();
        match &env.payload {
            qioqio_core::EventPayload::ModelRequest { model, reasoning_effort, .. } => {
                self.snapshot.note_model(model);
                self.snapshot.reasoning_effort =
                    reasoning_effort.map(|effort| format!("{effort:?}").to_ascii_lowercase());
                // The engine's request is the authoritative effort: whatever
                // it carries (or the profile default it reflects) counts as
                // confirmed, so unrelated error notices never roll it back.
                self.last_confirmed_effort = self.snapshot.reasoning_effort.clone();
                if self.snapshot.turn_phase != TurnPhase::WaitingApproval {
                    self.set_phase(TurnPhase::Streaming);
                }
                // Reasoning for this exchange started now (flush any earlier
                // unpaired request defensively).
                self.thinking_start.get_or_insert_with(Instant::now);
                if self.model_preview.finish() {
                    self.emit(UiEvent::ClearStreamingPreview);
                }
                self.model_preview.request_id = Some(env.id.clone());
                self.push_snapshot();
            }
            qioqio_core::EventPayload::ModelResponse { model, usage, .. } => {
                if self.model_preview.finish() {
                    self.emit(UiEvent::ClearStreamingPreview);
                }
                self.snapshot.note_model(model);
                self.snapshot.note_input_tokens(usage.input_tokens, self.context_window_tokens);
                if let Some(start) = self.thinking_start.take() {
                    self.turn_thinking_ms += start.elapsed().as_millis() as u64;
                }
                self.push_snapshot();
            }
            qioqio_core::EventPayload::ToolCall { call_id, tool_name, arguments } => {
                let title = self
                    .aggregator
                    .observe_tool_call(env)
                    .unwrap_or_else(|| concise_tool_title(tool_name, arguments));
                record_hud_tool_start(&mut self.snapshot, call_id.as_str(), tool_name, arguments);
                // The ToolCall envelope can arrive interleaved with the HITL
                // request it triggers (select order is unspecified): never
                // stomp a pending approval back to a running phase.
                if self.snapshot.turn_phase != TurnPhase::WaitingApproval {
                    self.set_phase(TurnPhase::RunningTool);
                }
                self.push_snapshot();
                if !self.model_preview.cancelled {
                    self.emit(UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress {
                        call_id: call_id.as_str().to_owned(),
                        tool_name: tool_name.clone(),
                        concise_title: title,
                    }));
                }
            }
            qioqio_core::EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                let blocks = self.aggregator.observe_tool_result(env);
                let (title, elapsed_ms) = blocks
                    .iter()
                    .find_map(|b| match b {
                        SemanticBlock::ToolCallBlock { concise_title, elapsed_ms, .. } => {
                            Some((concise_title.clone(), *elapsed_ms))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| (tool_name.clone(), None));
                record_hud_tool_finish(
                    &mut self.snapshot,
                    call_id.as_str(),
                    tool_name,
                    output.is_error,
                    elapsed_ms,
                );
                self.snapshot.has_foldable_output = true;
                self.emit(UiEvent::OutputExpandable(ExpandableOutputEntry::new(
                    call_id.as_str().to_owned(),
                    ExpandableOutputKind::ToolCall,
                    title,
                    output.content.clone(),
                    elapsed_ms,
                    output.is_error,
                )));
                self.push_snapshot();
                if tool_name != "spawn_subagent" {
                    for block in blocks {
                        self.emit(UiEvent::CommitBlock(block));
                    }
                }
            }
            qioqio_core::EventPayload::ExternalAgentOutput { stream, .. }
                if stream == qioqio_plugins::PYRIT_PROGRESS_STREAM =>
            {
                if self.model_preview.finish() {
                    self.emit(UiEvent::ClearStreamingPreview);
                }
                if self.snapshot.turn_phase == TurnPhase::WaitingApproval {
                    self.set_phase(TurnPhase::Streaming);
                }
            }
            qioqio_core::EventPayload::ExternalAgentOutput { executor_id, stream, content, .. }
                if matches!(stream.as_str(), "subagent_progress" | "subagent_settled") =>
            {
                if let Some(agent) = self.snapshot.subagent_activity.iter_mut().find(|agent| {
                    agent.call_id == *executor_id && agent.running
                }) {
                    if stream == "subagent_progress" {
                        agent.step = content.parse().ok();
                    } else {
                        agent.running = false;
                        agent.failed = content == "failed";
                    }
                    self.push_snapshot();
                }
            }
            _ => {
                // User input is surfaced as a UserPromptBlock at submit time;
                // verification / hook / blackboard / compaction / external /
                // steering events surface through `TranscriptAdded` above.
            }
        }
    }
}

pub struct UiController;

impl UiController {
    /// Spawns the headless protocol bridge: the bridge owns the raw
    /// controller-event and HITL streams and resolves approvals via
    /// `UiAction`s. Dropping a pending reply (e.g. on `Quit`) fails HITL
    /// closed upstream, matching the fail-closed approver contract.
    pub async fn spawn(
        controller: InteractiveSessionController,
        event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        hitl_rx: mpsc::Receiver<HitlUiRequest>,
    ) -> Result<UiControllerSession> {
        let (event_tx, ui_event_rx) = mpsc::unbounded_channel();
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let (snapshot_tx, snapshot_rx) = watch::channel(UiViewSnapshot::default());
        let state = BridgeState {
            controller,
            event_tx,
            snapshot_tx,
            snapshot: UiViewSnapshot::default(),
            paste_pool: PastePool::default(),
            approvals: Vec::new(),
            ask_users: Vec::new(),
            pending_confirms: Vec::new(),
            next_hitl_id: 1,
            session_allowed_tools: BTreeSet::new(),
            aggregator: ToolCallAggregator::default(),
            pre_approval_phase: TurnPhase::Streaming,
            context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
            thinking_start: None,
            model_preview: ModelPreview::default(),
            turn_thinking_ms: 0,
            session_started: Instant::now(),
            last_confirmed_effort: None,
        };
        tokio::spawn(bridge_loop(state, event_rx, hitl_rx, action_rx));
        Ok(UiControllerSession { action_tx, event_rx: ui_event_rx, snapshot_rx })
    }
}

async fn bridge_loop(
    mut state: BridgeState,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    action_rx: mpsc::UnboundedReceiver<UiAction>,
) {
    // Wrapped in `Option` so a closed channel disables its select branch
    // instead of spinning.
    let mut hitl_rx = Some(hitl_rx);
    let mut action_rx = Some(action_rx);
    loop {
        let hitl_fut = async {
            match hitl_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };
        let action_fut = async {
            match action_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            maybe_ev = event_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                state.handle_controller_event(ev).await;
            }
            maybe_hitl = hitl_fut => {
                match maybe_hitl {
                    Some(req) => state.handle_hitl(req),
                    None => hitl_rx = None,
                }
            }
            maybe_action = action_fut => {
                match maybe_action {
                    Some(action) => {
                        if state.handle_action(action).await {
                            break;
                        }
                    }
                    None => action_rx = None,
                }
            }
        }
        // Once the frontend stops consuming events there is no protocol
        // consumer left; end the bridge so queues cannot grow unbounded.
        if state.event_tx.is_closed() {
            break;
        }
    }
}

pub(super) fn count_project_rule_files(workdir: &std::path::Path, project_rules_tokens: u64) -> usize {
    const CANDIDATES: &[&str] = &["AGENTS.md", "CLAUDE.md", ".qioqio/rules.md", ".cursorrules"];
    let found = CANDIDATES.iter().filter(|rel| workdir.join(rel).is_file()).count();
    if found == 0 && project_rules_tokens > 0 { 1 } else { found }
}

fn record_hud_tool_start(
    snap: &mut UiViewSnapshot,
    call_id: &str,
    tool_name: &str,
    arguments: &serde_json::Value,
) {
    if let Some(entry) = snap.tool_activity.iter_mut().find(|t| t.name == tool_name) {
        entry.running = entry.running.saturating_add(1);
    } else {
        snap.tool_activity.push(HudToolActivity {
            name: tool_name.to_owned(),
            count: 0,
            running: 1,
            failed: 0,
        });
    }
    if tool_name == "spawn_subagent" {
        let name = arguments
            .get("role")
            .or_else(|| arguments.get("agent"))
            .or_else(|| arguments.get("name"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Subagent")
            .to_owned();
        let summary = arguments
            .get("task")
            .or_else(|| arguments.get("prompt"))
            .or_else(|| arguments.get("description"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
            .unwrap_or("running subagent task")
            .trim()
            .to_owned();
        snap.subagent_activity.push(HudSubagentActivity {
            call_id: call_id.to_owned(),
            name,
            summary,
            step: None,
            running: true,
            failed: false,
            elapsed_ms: None,
        });
    }
}

fn record_hud_tool_finish(
    snap: &mut UiViewSnapshot,
    call_id: &str,
    tool_name: &str,
    is_error: bool,
    elapsed_ms: Option<u64>,
) {
    if let Some(entry) = snap.tool_activity.iter_mut().find(|t| t.name == tool_name) {
        entry.running = entry.running.saturating_sub(1);
        entry.count = entry.count.saturating_add(1);
        if is_error {
            entry.failed = entry.failed.saturating_add(1);
        }
    } else {
        snap.tool_activity.push(HudToolActivity {
            name: tool_name.to_owned(),
            count: 1,
            running: 0,
            failed: usize::from(is_error),
        });
    }
    if tool_name == "spawn_subagent"
        && let Some(sub) = snap.subagent_activity.iter_mut().find(|s| s.call_id == call_id)
    {
        sub.running = false;
        sub.failed |= is_error;
        sub.elapsed_ms = elapsed_ms;
    }
}
