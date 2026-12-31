//! Live bridge connecting `qioqio-desktop` to a `qioqio-daemon` / `qioqiod` Harness session.
//!
//! Replaces `mock_engine::spawn_mock_turn_stream` when attached to a live session host,
//! translating [`ServerFrame`] protocol frames (`EventDelta`, `PendingHitl`, `ActionableAlert`)
//! into structured UI deltas while sending `FollowUp`, `HitlDecision`, `CancelCurrentTurn`,
//! and `Detach` frames back to the single session owner.

use anyhow::{Context, Result, anyhow};
use qioqio_core::{
    BlackboardLayer, BlackboardOp, ChatMessage, EventPayload, SessionId, estimate_input_tokens,
};
use qioqio_daemon::{
    AttachOptions, AttachTarget, AttachmentRef, ClientFrame, ServerFrame, SessionCapability,
    attach_session,
};
use tokio::sync::mpsc;

use crate::domain::{
    ApprovalTier, MissionSnapshotSummary, TaskSource, ThreadMilestone, ThreadTaskItem, ToolKind,
    ToolStatus, WorkLogEntry,
};
use crate::state::live_turn::{
    AcpDynamicConfigOption, parse_acp_config_options, parse_plan_update_payload,
};

/// Structured live event emitted by [`HarnessSessionBridge`] toward `DesktopStore`.
#[derive(Clone, Debug)]
pub enum HarnessUiDelta {
    Connected {
        session_id: SessionId,
        head_seq: u64,
        awaiting_catchup: bool,
        compaction_capability: SessionCapability,
        active_context_tokens_est: Option<u64>,
        last_input_tokens: Option<u64>,
        last_turn_input_tokens: Option<u64>,
        context_limit_tokens: Option<u64>,
    },
    InitialSyncComplete {
        thread_id: String,
    },
    StatusSynced {
        thread_id: String,
        compaction_capability: SessionCapability,
        active_context_tokens_est: Option<u64>,
        last_input_tokens: Option<u64>,
        last_turn_input_tokens: Option<u64>,
        context_limit_tokens: Option<u64>,
    },
    MarkdownChunk {
        thread_id: String,
        turn_id: String,
        chunk: String,
        tokens_out: u64,
    },
    ThinkingChunk {
        thread_id: String,
        turn_id: String,
        chunk: String,
    },
    ToolUpdate {
        thread_id: String,
        turn_id: String,
        entry: WorkLogEntry,
    },
    ApprovalRequested {
        thread_id: String,
        request_id: String,
        tier: ApprovalTier,
        tool_name: String,
        prompt: String,
        reason: String,
    },
    AskUserRequested {
        thread_id: String,
        request_id: String,
        question: String,
        options: Vec<String>,
        default_option: Option<String>,
        high_risk: bool,
    },
    Notice {
        kind: String,
        message: String,
    },
    AcpCapabilities {
        executor_id: String,
        options: Vec<AcpDynamicConfigOption>,
    },
    PlanUpdated {
        thread_id: String,
        tasks: Vec<ThreadTaskItem>,
        milestones: Vec<ThreadMilestone>,
        replace_all: bool,
    },
    ScheduleUpdated {
        thread_id: String,
        action: String,
    },
    BlackboardMutated {
        thread_id: String,
        op: BlackboardOp,
        key: String,
        layer: BlackboardLayer,
        author: String,
    },
    SteeringInjected {
        thread_id: String,
        turn_id: String,
        content: String,
        source: String,
        is_historical: bool,
    },
    TurnComplete {
        thread_id: String,
        turn_id: String,
        tokens_in: u64,
        cached_tokens: u64,
        is_historical: bool,
    },
    CompactionRecorded {
        thread_id: String,
        checkpoint_event_id: String,
        request_id: Option<String>,
        summary: String,
        kept_messages_count: usize,
        active_context_tokens_est: u64,
        is_historical: bool,
    },
    MissionSnapshotUpdated {
        snapshot: MissionSnapshotSummary,
    },
    Disconnected {
        reason: String,
    },
}

/// Live bidirectional handle to a `qioqio-daemon` / `qioqiod` Harness session.
#[derive(Clone)]
pub struct HarnessSessionBridge {
    session_id: SessionId,
    compaction_capability: std::sync::Arc<std::sync::RwLock<SessionCapability>>,
    active_turn_id: std::sync::Arc<std::sync::RwLock<String>>,
    cmd_tx: mpsc::UnboundedSender<ClientFrame>,
}

impl HarnessSessionBridge {
    /// Attaches to `target` using `options` and spawns a background frame-pumping task.
    pub async fn connect(
        target: AttachTarget,
        options: AttachOptions,
        thread_id: String,
        turn_id: String,
    ) -> Result<(Self, mpsc::UnboundedReceiver<HarnessUiDelta>)> {
        let from_seq = options.subscribe_from_seq;
        let mut attached = attach_session(target, options)
            .await
            .context("attach to Harness daemon session")?;
        let session_id = attached.session_id().clone();
        let head_seq = attached.welcome.current_head_seq;
        let mut awaiting_initial_catchup = head_seq > from_seq;
        let snap = attached.welcome.status_snapshot.clone();
        let compaction_capability =
            std::sync::Arc::new(std::sync::RwLock::new(snap.compaction_capability));
        let cap_for_task = std::sync::Arc::clone(&compaction_capability);
        let active_turn_id = std::sync::Arc::new(std::sync::RwLock::new(turn_id));
        let turn_id_for_task = std::sync::Arc::clone(&active_turn_id);

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClientFrame>();
        let (delta_tx, delta_rx) = mpsc::unbounded_channel::<HarnessUiDelta>();

        let _ = delta_tx.send(HarnessUiDelta::Connected {
            session_id: session_id.clone(),
            head_seq,
            awaiting_catchup: awaiting_initial_catchup,
            compaction_capability: snap.compaction_capability,
            active_context_tokens_est: snap.active_context_tokens_est,
            last_input_tokens: snap.last_input_tokens,
            last_turn_input_tokens: snap.last_turn_input_tokens,
            context_limit_tokens: snap.context_limit_tokens,
        });
        if awaiting_initial_catchup {
            // Ping serves as a protocol-level catch-up completion barrier if cold replay stops
            // before `head_seq`; the daemon handles ClientFrames strictly after catch-up finishes.
            let _ = attached.send(&ClientFrame::Ping { ts_ms: 0 }).await;
        }

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        match maybe_cmd {
                            Some(ClientFrame::Detach) => {
                                let _ = attached.detach().await;
                                let _ = delta_tx.send(HarnessUiDelta::Disconnected {
                                    reason: "detached".to_owned(),
                                });
                                break;
                            }
                            Some(frame) => {
                                if let Err(err) = attached.send(&frame).await {
                                    let _ = delta_tx.send(HarnessUiDelta::Disconnected {
                                        reason: format!("send failed: {err}"),
                                    });
                                    break;
                                }
                            }
                            None => {
                                let _ = attached.detach().await;
                                break;
                            }
                        }
                    }
                    recv_res = attached.recv() => {
                        match recv_res {
                            Ok(Some(frame)) => {
                                if let ServerFrame::StatusUpdate { ref status_snapshot } = frame
                                    && let Ok(mut g) = cap_for_task.write()
                                {
                                    *g = status_snapshot.compaction_capability;
                                }
                                let (finish_before, finish_after) = if awaiting_initial_catchup {
                                    match &frame {
                                        ServerFrame::EventDelta { seq, .. } if *seq < head_seq => {
                                            (false, false)
                                        }
                                        ServerFrame::EventDelta { seq, .. } if *seq == head_seq => {
                                            (false, true)
                                        }
                                        _ => (true, false),
                                    }
                                } else {
                                    (false, false)
                                };
                                if finish_before {
                                    awaiting_initial_catchup = false;
                                    if delta_tx
                                        .send(HarnessUiDelta::InitialSyncComplete {
                                            thread_id: thread_id.clone(),
                                        })
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                                let current_turn_id = turn_id_for_task
                                    .read()
                                    .map(|g| g.clone())
                                    .unwrap_or_default();
                                for delta in translate_server_frame_with_baseline(
                                    frame,
                                    &thread_id,
                                    &current_turn_id,
                                    head_seq,
                                ) {
                                    if delta_tx.send(delta).is_err() {
                                        return;
                                    }
                                }
                                if finish_after {
                                    awaiting_initial_catchup = false;
                                    if delta_tx
                                        .send(HarnessUiDelta::InitialSyncComplete {
                                            thread_id: thread_id.clone(),
                                        })
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            Ok(None) => {
                                let _ = delta_tx.send(HarnessUiDelta::Disconnected {
                                    reason: "server closed connection".to_owned(),
                                });
                                break;
                            }
                            Err(err) => {
                                let _ = delta_tx.send(HarnessUiDelta::Disconnected {
                                    reason: format!("recv failed: {err}"),
                                });
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok((
            Self {
                session_id,
                compaction_capability,
                active_turn_id,
                cmd_tx,
            },
            delta_rx,
        ))
    }

    pub fn set_active_turn_id(&self, turn_id: impl Into<String>) {
        if let Ok(mut g) = self.active_turn_id.write() {
            *g = turn_id.into();
        }
    }

    #[must_use]
    pub fn active_turn_id(&self) -> String {
        self.active_turn_id
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub fn compaction_capability(&self) -> SessionCapability {
        self.compaction_capability
            .read()
            .map(|g| *g)
            .unwrap_or(SessionCapability::Unknown)
    }

    pub fn compact(&self, target_tokens: Option<usize>, request_id: Option<String>) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::Compact {
                target_tokens,
                keep_recent: None,
                request_id,
            })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn send_follow_up(&self, prompt: impl Into<String>, attachments: Vec<AttachmentRef>) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::FollowUp {
                prompt: prompt.into(),
                attachments,
            })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn send_steer(
        &self,
        target_agent: Option<String>,
        message: impl Into<String>,
    ) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::Steer {
                target_agent,
                message: message.into(),
            })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn resolve_hitl(
        &self,
        request_id: impl Into<String>,
        approved: bool,
        user_input: Option<String>,
    ) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::HitlDecision {
                request_id: request_id.into(),
                approved,
                user_input,
            })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn cancel_current_turn(&self, target_agent: Option<String>) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::CancelCurrentTurn { target_agent })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn send_pause(&self, release_lock: bool) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::Pause { release_lock })
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn send_resume(&self) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::Resume)
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn reload_mcp(&self) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::ReloadMcp)
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_mission_control(
        &self,
        mission_id: impl Into<String>,
        unit_id: Option<String>,
        action: impl Into<String>,
        release_lock: bool,
        message: Option<String>,
        additional_tokens: Option<u64>,
        additional_wall_secs: Option<u64>,
    ) -> Result<()> {
        let frame = encode_mission_control_frame(
            mission_id,
            unit_id,
            action,
            release_lock,
            message,
            additional_tokens,
            additional_wall_secs,
        );
        self.cmd_tx
            .send(frame)
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }

    pub fn detach(&self) -> Result<()> {
        self.cmd_tx
            .send(ClientFrame::Detach)
            .map_err(|_| anyhow!("harness bridge channel closed"))
    }
}

/// Pure encoder constructing a [`ClientFrame::MissionControl`] wire command.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn encode_mission_control_frame(
    mission_id: impl Into<String>,
    unit_id: Option<String>,
    action: impl Into<String>,
    release_lock: bool,
    message: Option<String>,
    additional_tokens: Option<u64>,
    additional_wall_secs: Option<u64>,
) -> ClientFrame {
    ClientFrame::MissionControl {
        mission_id: mission_id.into(),
        unit_id,
        action: action.into(),
        release_lock,
        message,
        additional_tokens,
        additional_wall_secs,
    }
}

fn classify_tool_kind(tool_name: &str) -> ToolKind {
    let lower = tool_name.to_ascii_lowercase();
    if lower.starts_with("bb_") || lower.contains("blackboard") {
        ToolKind::Blackboard
    } else if lower.contains("read") {
        ToolKind::Read
    } else if lower.contains("write") {
        ToolKind::Write
    } else if lower.contains("edit") || lower.contains("patch") {
        ToolKind::Edit
    } else if lower.contains("rg") || lower.contains("search") || lower.contains("grep") {
        ToolKind::Search
    } else if lower.contains("subagent")
        || lower.contains("spawn")
        || lower.contains("orchestrate")
        || lower.contains("agent")
    {
        ToolKind::SubAgent
    } else if lower.contains("mcp") || lower.contains("fetch") {
        ToolKind::Mcp
    } else {
        ToolKind::Bash
    }
}

fn extract_bridge_tool_target(kind: ToolKind, arguments: &serde_json::Value) -> String {
    if kind == ToolKind::Blackboard {
        for field in ["key", "prefix", "id", "name", "target"] {
            if let Some(val) = arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return val.to_owned();
            }
        }
    }
    if matches!(kind, ToolKind::Search | ToolKind::Mcp) {
        for field in ["query", "Query", "task", "url", "URL", "pattern", "path"] {
            if let Some(val) = arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return val.to_owned();
            }
        }
    }
    arguments.to_string()
}

/// Pure translation from daemon [`ServerFrame`] to GPUI [`HarnessUiDelta`]s (treating all
/// `EventDelta` frames as live).
pub fn translate_server_frame(
    frame: ServerFrame,
    thread_id: &str,
    turn_id: &str,
) -> Vec<HarnessUiDelta> {
    translate_server_frame_with_baseline(frame, thread_id, turn_id, 0)
}

/// Pure translation from daemon [`ServerFrame`] to GPUI [`HarnessUiDelta`]s, marking catch-up
/// `EventDelta` records with `seq <= welcome_head_seq` as historical replay so replayed events
/// populate timeline cards without overwriting newer authoritative `Welcome` / `StatusUpdate`
/// context metrics.
pub fn translate_server_frame_with_baseline(
    frame: ServerFrame,
    thread_id: &str,
    turn_id: &str,
    welcome_head_seq: u64,
) -> Vec<HarnessUiDelta> {
    match frame {
        ServerFrame::Welcome {
            session_id,
            current_head_seq,
            status_snapshot,
            ..
        } => vec![HarnessUiDelta::Connected {
            session_id,
            head_seq: current_head_seq,
            awaiting_catchup: current_head_seq > 0,
            compaction_capability: status_snapshot.compaction_capability,
            active_context_tokens_est: status_snapshot.active_context_tokens_est,
            last_input_tokens: status_snapshot.last_input_tokens,
            last_turn_input_tokens: status_snapshot.last_turn_input_tokens,
            context_limit_tokens: status_snapshot.context_limit_tokens,
        }],
        ServerFrame::EventDelta { seq, event } => {
            let is_historical = welcome_head_seq > 0 && seq <= welcome_head_seq;
            match event.payload {
                EventPayload::ModelResponse {
                    content,
                    reasoning_content,
                    tool_calls,
                    usage,
                    finish_reason,
                    ..
                } => {
                    let mut out = Vec::new();
                    if let Some(reasoning) = reasoning_content
                        && !reasoning.is_empty()
                    {
                        out.push(HarnessUiDelta::ThinkingChunk {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            chunk: reasoning,
                        });
                    }
                    if !content.is_empty() {
                        out.push(HarnessUiDelta::MarkdownChunk {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            chunk: content,
                            tokens_out: usage.output_tokens,
                        });
                    }
                    for tc in &tool_calls {
                        let kind = classify_tool_kind(&tc.name);
                        let target = extract_bridge_tool_target(kind, &tc.arguments);
                        out.push(HarnessUiDelta::ToolUpdate {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            entry: WorkLogEntry {
                                id: tc.call_id.as_str().to_owned(),
                                kind,
                                title: tc.name.clone(),
                                target,
                                status: ToolStatus::Running,
                                duration_ms: 0,
                                summary: format!("Running {}...", tc.name),
                                detail_output: tc.arguments.to_string(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                        });
                    }
                    if tool_calls.is_empty()
                        && !matches!(finish_reason, qioqio_core::FinishReason::ToolCalls)
                    {
                        out.push(HarnessUiDelta::TurnComplete {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            tokens_in: usage.input_tokens,
                            cached_tokens: usage.cached_tokens,
                            is_historical,
                        });
                    }
                    out
                }
                EventPayload::ExternalAgentOutput {
                    executor_id,
                    stream,
                    content,
                    is_final,
                    ..
                } => {
                    let mut out = Vec::new();
                    if stream == "stdout" && !content.is_empty() {
                        out.push(HarnessUiDelta::MarkdownChunk {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            chunk: content,
                            tokens_out: 0,
                        });
                    } else if matches!(stream.as_str(), "thought" | "pyrit_progress")
                        && !content.is_empty()
                    {
                        let chunk = if stream == "pyrit_progress" && !content.ends_with('\n') {
                            format!("{content}\n")
                        } else {
                            content
                        };
                        out.push(HarnessUiDelta::ThinkingChunk {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            chunk,
                        });
                    } else if stream == "capability"
                        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&content)
                    {
                        let options = parse_acp_config_options(&val);
                        if !options.is_empty() {
                            out.push(HarnessUiDelta::AcpCapabilities {
                                executor_id,
                                options,
                            });
                        }
                    } else if matches!(stream.as_str(), "plan" | "plan_update")
                        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&content)
                    {
                        let (tasks, milestones) =
                            parse_plan_update_payload(thread_id, TaskSource::AcpPlan, &val);
                        if !tasks.is_empty() || !milestones.is_empty() {
                            out.push(HarnessUiDelta::PlanUpdated {
                                thread_id: thread_id.to_owned(),
                                tasks,
                                milestones,
                                replace_all: false,
                            });
                        }
                    }
                    if stream == "stdout" && is_final {
                        out.push(HarnessUiDelta::TurnComplete {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            tokens_in: 0,
                            cached_tokens: 0,
                            is_historical,
                        });
                    }
                    out
                }
                EventPayload::CompactionCheckpoint {
                    summary,
                    kept_messages,
                    request_id,
                    ..
                } => {
                    let mut msgs = Vec::with_capacity(1 + kept_messages.len());
                    msgs.push(ChatMessage::system(format!("Compaction summary:\n{summary}")));
                    msgs.extend(kept_messages.iter().cloned());
                    let active_context_tokens_est =
                        estimate_input_tokens("", &msgs, std::iter::empty());
                    vec![HarnessUiDelta::CompactionRecorded {
                        thread_id: thread_id.to_owned(),
                        checkpoint_event_id: event.id.as_str().to_owned(),
                        request_id,
                        summary,
                        kept_messages_count: kept_messages.len(),
                        active_context_tokens_est,
                        is_historical,
                    }]
                }
                EventPayload::BlackboardMutation {
                    op,
                    key,
                    layer,
                    author,
                } => vec![HarnessUiDelta::BlackboardMutated {
                    thread_id: thread_id.to_owned(),
                    op,
                    key,
                    layer,
                    author: author.as_str().to_owned(),
                }],
                EventPayload::SteeringInject { content, source } => {
                    if qioqio_core::is_plugin_context_source(&source) {
                        Vec::new()
                    } else {
                        vec![HarnessUiDelta::SteeringInjected {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            content,
                            source,
                            is_historical,
                        }]
                    }
                }
                EventPayload::ToolCall {
                    call_id,
                    tool_name,
                    arguments,
                } => {
                    let kind = classify_tool_kind(&tool_name);
                    let target = extract_bridge_tool_target(kind, &arguments);
                    vec![HarnessUiDelta::ToolUpdate {
                        thread_id: thread_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        entry: WorkLogEntry {
                            id: call_id.as_str().to_owned(),
                            kind,
                            title: tool_name.clone(),
                            target,
                            status: ToolStatus::Running,
                            duration_ms: 0,
                            summary: format!("Running {tool_name}..."),
                            detail_output: arguments.to_string(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        },
                    }]
                }
                EventPayload::ToolResult {
                    call_id,
                    tool_name,
                    output,
                    duration_ms,
                } => {
                    let mut deltas = Vec::new();
                    if !output.is_error
                        && matches!(tool_name.as_str(), "update_plan" | "todo")
                        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&output.content)
                    {
                        let replace_all = val
                            .get("replace_all")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if tool_name == "update_plan" || replace_all {
                            let (tasks, milestones) =
                                parse_plan_update_payload(thread_id, TaskSource::NativePlan, &val);
                            if !tasks.is_empty() || !milestones.is_empty() || replace_all {
                                deltas.push(HarnessUiDelta::PlanUpdated {
                                    thread_id: thread_id.to_owned(),
                                    tasks,
                                    milestones,
                                    replace_all,
                                });
                            }
                        }
                    }
                    if !output.is_error && tool_name == "schedule" {
                        let action = serde_json::from_str::<serde_json::Value>(&output.content)
                            .ok()
                            .and_then(|v| {
                                v.get("action")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_owned)
                            })
                            .unwrap_or_else(|| "updated".to_owned());
                        deltas.push(HarnessUiDelta::ScheduleUpdated {
                            thread_id: thread_id.to_owned(),
                            action,
                        });
                    }
                    deltas.push(HarnessUiDelta::ToolUpdate {
                        thread_id: thread_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        entry: WorkLogEntry {
                            id: call_id.as_str().to_owned(),
                            kind: classify_tool_kind(&tool_name),
                            title: tool_name.clone(),
                            target: tool_name,
                            status: if output.is_error {
                                ToolStatus::Failed
                            } else {
                                ToolStatus::Success
                            },
                            duration_ms,
                            summary: if output.is_error {
                                "Tool returned error".to_owned()
                            } else {
                                "Completed".to_owned()
                            },
                            detail_output: output.content,
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        },
                    });
                    deltas
                }
                EventPayload::VerificationResult {
                    verifier,
                    passed,
                    summary,
                    diagnostics,
                } => vec![HarnessUiDelta::ToolUpdate {
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    entry: WorkLogEntry {
                        id: format!("verify-{verifier}"),
                        kind: ToolKind::Bash,
                        title: format!("Verify ({verifier})"),
                        target: verifier,
                        status: if passed {
                            ToolStatus::Success
                        } else {
                            ToolStatus::Failed
                        },
                        duration_ms: 0,
                        summary,
                        detail_output: diagnostics.join("\n"),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                }],
                _ => Vec::new(),
            }
        }
        ServerFrame::PendingHitl {
            request_id,
            prompt,
            high_risk_reason,
            options,
            default_option,
            high_risk,
            is_ask_user,
        } => {
            if is_ask_user {
                // Structured ask-user card (`ask_user` tool / M18 refusal rescue): render a
                // real multi-option question card, never a binary approval.
                vec![HarnessUiDelta::AskUserRequested {
                    thread_id: thread_id.to_owned(),
                    request_id,
                    question: prompt,
                    options,
                    default_option,
                    high_risk,
                }]
            } else {
                let tier = if high_risk
                    || high_risk_reason.to_ascii_lowercase().contains("high")
                    || high_risk_reason.to_ascii_lowercase().contains("destructive")
                {
                    ApprovalTier::HighRisk
                } else {
                    ApprovalTier::Standard
                };
                vec![HarnessUiDelta::ApprovalRequested {
                    thread_id: thread_id.to_owned(),
                    request_id,
                    tier,
                    tool_name: "harness_hitl".to_owned(),
                    prompt,
                    reason: high_risk_reason,
                }]
            }
        }
        ServerFrame::ActionableAlert { kind, message, .. } => {
            vec![HarnessUiDelta::Notice { kind, message }]
        }
        ServerFrame::StatusUpdate { status_snapshot } => vec![HarnessUiDelta::StatusSynced {
            thread_id: thread_id.to_owned(),
            compaction_capability: status_snapshot.compaction_capability,
            active_context_tokens_est: status_snapshot.active_context_tokens_est,
            last_input_tokens: status_snapshot.last_input_tokens,
            last_turn_input_tokens: status_snapshot.last_turn_input_tokens,
            context_limit_tokens: status_snapshot.context_limit_tokens,
        }],
        ServerFrame::CompactResult(outcome) => {
            if outcome.compacted {
                if let Some(ckpt_id) = outcome.checkpoint_event_id {
                    vec![HarnessUiDelta::CompactionRecorded {
                        thread_id: thread_id.to_owned(),
                        checkpoint_event_id: ckpt_id,
                        request_id: None,
                        summary: outcome.summary.unwrap_or_else(|| {
                            format!(
                                "Compacted active context from {} to {} messages.",
                                outcome.before_messages, outcome.after_messages
                            )
                        }),
                        kept_messages_count: outcome.kept_messages_count,
                        active_context_tokens_est: outcome.after_estimated_tokens,
                        is_historical: false,
                    }]
                } else {
                    Vec::new()
                }
            } else {
                vec![HarnessUiDelta::Notice {
                    kind: "compact_noop".to_owned(),
                    message: outcome
                        .reason
                        .unwrap_or_else(|| "Nothing to compact.".to_owned()),
                }]
            }
        }
        ServerFrame::MissionSummarySnapshot(snapshot) => {
            vec![HarnessUiDelta::MissionSnapshotUpdated {
                snapshot: snapshot.into(),
            }]
        }
        ServerFrame::Error { code, message } => vec![HarnessUiDelta::Notice {
            kind: format!("error:{code}"),
            message,
        }],
        ServerFrame::Pong { .. } => Vec::new(),
    }
}
