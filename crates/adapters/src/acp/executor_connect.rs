use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, McpServer, NewSessionRequest,
    PromptRequest, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SessionUpdate, TextContent, ToolCallStatus,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client, LineDirection};
use qioqio_core::{
    AgentTask, EventPayload, HookStage, TokenUsage, ToolCallId, ToolOutput,
};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::adapter::{
    AcpAgentAdapter, RunResultSlot, StreamItem, parse_acp_meta_usage,
    parse_prompt_response_usage,
};
use super::policy::{
    evaluate_sync_policy, extract_content_text, resolve_permission_outcome, to_permission_view,
};
use super::types::{AcpPermissionDecision, AcpPermissionPolicy};

impl AcpAgentAdapter {
    /// Phase 2+3: build the ACP client connection future (notification/request
    /// handlers and the initialize/new-session/prompt exchange). Returned future is
    /// raced against cancellation/wall/budget deadlines by the caller.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) fn exec_phase_connect(
        &self,
        task: &AgentTask,
        abs_cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        merged_env: BTreeMap<String, String>,
        stream_tx: mpsc::UnboundedSender<StreamItem>,
        executor_id: String,
        task_token: &CancellationToken,
        budget_rx: watch::Receiver<Option<String>>,
        result_slot: Arc<Mutex<RunResultSlot>>,
        wall_deadline: Option<tokio::time::Instant>,
    ) -> impl Future<Output = Result<(), agent_client_protocol::Error>> {
        let stderr_tx = stream_tx.clone();
        let stderr_exec_id = executor_id.clone();
        let agent = AcpAgent::new(
            AcpAgentConfig::new(&self.config.command)
                .args(self.config.args.clone())
                .envs(merged_env),
        )
        .with_debug(move |line, dir| {
            if matches!(dir, LineDirection::Stderr) {
                let _ = stderr_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: stderr_exec_id.clone(),
                    stream: "stderr".to_owned(),
                    content: line.to_owned(),
                    is_final: false,
                }));
            }
        });

        let notif_tx = stream_tx.clone();
        let notif_exec_id = executor_id.clone();
        let active_tools: Arc<std::sync::Mutex<HashMap<String, (String, std::time::Instant)>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let notif_active_tools = Arc::clone(&active_tools);

        let perm_policy = self.config.permission_policy.clone();
        let perm_tx = stream_tx.clone();

        let full_prompt = if task.static_system_prefix.is_empty() {
            task.prompt.clone()
        } else {
            format!("{}\n\n{}", task.static_system_prefix, task.prompt)
        };

        let inner_slot = Arc::clone(&result_slot);
        let inner_token = task_token.clone();
        let inner_budget_rx = budget_rx.clone();
        let grace_ms = self.config.cancel_grace_ms;

        Client
            .v1()
            .name("qioqio-harness")
            .on_receive_notification(
                async move |notif: SessionNotification, _cx: ConnectionTo<Agent>| {
                    match notif.update {
                        SessionUpdate::AgentMessageChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::TextChunk(text.clone()));
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "stdout".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::AgentThoughtChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "thought".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::UserMessageChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "user_echo".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::ToolCall(tc) => {
                            let call_id_str = tc.tool_call_id.to_string();
                            let tool_name = tc
                                .name
                                .clone()
                                .filter(|n| !n.trim().is_empty())
                                .or_else(|| (!tc.title.trim().is_empty()).then(|| tc.title.clone()))
                                .unwrap_or_else(|| "acp_tool".to_owned());
                            if let Ok(mut active) = notif_active_tools.lock() {
                                active.insert(
                                    call_id_str.clone(),
                                    (tool_name.clone(), std::time::Instant::now()),
                                );
                            }
                            let args = tc.raw_input.clone().unwrap_or_else(|| {
                                json!({
                                    "title": tc.title,
                                    "status": format!("{:?}", tc.status),
                                })
                            });
                            let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolCall {
                                call_id: ToolCallId::from_string(call_id_str),
                                tool_name,
                                arguments: args,
                            }));
                        }
                        SessionUpdate::ToolCallUpdate(tcu) => {
                            let status = tcu.fields.status;
                            let is_terminal = matches!(
                                status,
                                Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                            );
                            if is_terminal || tcu.fields.raw_output.is_some() {
                                let call_id_str = tcu.tool_call_id.to_string();
                                let tracked = notif_active_tools
                                    .lock()
                                    .ok()
                                    .and_then(|mut active| active.remove(&call_id_str));
                                let (tracked_name, duration_ms) = match tracked {
                                    Some((name, started)) => {
                                        (Some(name), started.elapsed().as_millis() as u64)
                                    }
                                    None => (None, 0),
                                };
                                let tool_name = tcu
                                    .fields
                                    .name
                                    .clone()
                                    .filter(|n| !n.trim().is_empty())
                                    .or(tracked_name)
                                    .or_else(|| {
                                        tcu.fields.title.clone().filter(|t| !t.trim().is_empty())
                                    })
                                    .unwrap_or_else(|| "acp_tool".to_owned());
                                let content = tcu
                                    .fields
                                    .raw_output
                                    .as_ref()
                                    .map_or_else(|| format!("{:?}", status), ToString::to_string);
                                let output = if matches!(status, Some(ToolCallStatus::Failed)) {
                                    ToolOutput::err(content)
                                } else {
                                    ToolOutput::ok(content)
                                };
                                let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolResult {
                                    call_id: ToolCallId::from_string(call_id_str),
                                    tool_name,
                                    output,
                                    duration_ms,
                                }));
                            } else {
                                let summary = serde_json::to_string(&tcu)
                                    .unwrap_or_else(|_| "tool_call_update".to_owned());
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "tool_call_update".to_owned(),
                                        content: summary,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::Plan(plan) => {
                            let summary = serde_json::to_string(&plan)
                                .unwrap_or_else(|_| "plan".to_owned());
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "plan".to_owned(),
                                    content: summary,
                                    is_final: false,
                                },
                            ));
                        }
                        SessionUpdate::PlanUpdate(plan_upd) => {
                            let summary = serde_json::to_string(&plan_upd)
                                .unwrap_or_else(|_| "plan_update".to_owned());
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "plan_update".to_owned(),
                                    content: summary,
                                    is_final: false,
                                },
                            ));
                        }
                        SessionUpdate::UsageUpdate(usage) => {
                            let parsed = parse_acp_meta_usage(usage.meta.as_ref())
                                .map(|mut u| {
                                    if u.total_tokens() == 0 && usage.used > 0 {
                                        u.input_tokens = usage.used;
                                    }
                                    u
                                })
                                .unwrap_or(TokenUsage {
                                    input_tokens: usage.used,
                                    ..TokenUsage::default()
                                });
                            let _ = notif_tx.send(StreamItem::Usage {
                                usage: parsed,
                                cumulative: true,
                            });
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "usage".to_owned(),
                                    content: json!({
                                        "used": usage.used,
                                        "size": usage.size,
                                        "input_tokens": parsed.input_tokens,
                                        "output_tokens": parsed.output_tokens,
                                        "cached_tokens": parsed.cached_tokens,
                                        "reasoning_tokens": parsed.reasoning_tokens,
                                    })
                                    .to_string(),
                                    is_final: false,
                                },
                            ));
                        }
                        other => {
                            if let Ok(raw) = serde_json::to_string(&other) {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "update".to_owned(),
                                        content: raw,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: RequestPermissionRequest, responder, cx: ConnectionTo<Agent>| {
                    let view = to_permission_view(&req);
                    match &perm_policy {
                        AcpPermissionPolicy::AsyncCustom(cb) => {
                            let cb = Arc::clone(cb);
                            let perm_tx = perm_tx.clone();
                            let title = view.title.clone();
                            let handle = tokio::spawn(async move { cb(view).await });
                            struct AbortHandleOnDrop(Option<tokio::task::AbortHandle>);
                            impl Drop for AbortHandleOnDrop {
                                fn drop(&mut self) {
                                    if let Some(abort_handle) = self.0.take() {
                                        abort_handle.abort();
                                    }
                                }
                            }
                            cx.spawn(async move {
                                let mut abort_guard = AbortHandleOnDrop(Some(handle.abort_handle()));
                                let join_res = handle.await;
                                abort_guard.0 = None;
                                let decision = match join_res {
                                    Ok(decision) => decision,
                                    Err(join_err) => {
                                        tracing::warn!(
                                            error = %join_err,
                                            title = %title,
                                            "ACP AsyncCustom permission callback panicked/aborted; failing closed"
                                        );
                                        AcpPermissionDecision::Deny {
                                            reason: format!(
                                                "fail-closed: async permission callback failed ({join_err})"
                                            ),
                                        }
                                    }
                                };
                                let (outcome, decision_str, reason) =
                                    resolve_permission_outcome(&req, &decision);
                                let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                    stage: HookStage::WrapToolCall,
                                    plugin_id: "acp_permission".to_owned(),
                                    decision: decision_str.to_owned(),
                                    reason: reason.or(Some(title)),
                                }));
                                responder.respond(RequestPermissionResponse::new(outcome))
                            })?;
                            Ok(())
                        }
                        sync_policy => {
                            let decision = evaluate_sync_policy(sync_policy, &view);
                            let (outcome, decision_str, reason) =
                                resolve_permission_outcome(&req, &decision);
                            let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                stage: HookStage::WrapToolCall,
                                plugin_id: "acp_permission".to_owned(),
                                decision: decision_str.to_owned(),
                                reason: reason.or(Some(view.title)),
                            }));
                            responder.respond(RequestPermissionResponse::new(outcome))
                        }
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
                let init_fut = cx
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task();
                let _init_resp = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = init_fut => res?,
                };

                let new_sess_fut = cx
                    .send_request(NewSessionRequest::new(abs_cwd).mcp_servers(mcp_servers))
                    .block_task();
                let new_sess = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = new_sess_fut => res?,
                };

                let acp_session_id = new_sess.session_id.clone();
                let prompt_req = PromptRequest::new(
                    acp_session_id.clone(),
                    vec![ContentBlock::Text(TextContent::new(full_prompt))],
                );

                let mut prompt_fut = std::pin::pin!(cx.send_request(prompt_req).block_task());
                let mut budget_rx = inner_budget_rx;

                tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                    }
                    _ = async {
                        loop {
                            if budget_rx.borrow().is_some() {
                                break;
                            }
                            if budget_rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    } => {
                        let reason = budget_rx.borrow().clone();
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.token_budget_reason = reason;
                        }
                    }
                    res = &mut prompt_fut => {
                        match res {
                            Ok(prompt_resp) => {
                                let prompt_usage = parse_prompt_response_usage(&prompt_resp);
                                if let Ok(mut guard) = inner_slot.lock() {
                                    guard.stop_reason = Some(prompt_resp.stop_reason);
                                    guard.prompt_usage = prompt_usage;
                                }
                            }
                            Err(err) => {
                                if let Ok(mut guard) = inner_slot.lock() {
                                    guard.error = Some(err.to_string());
                                }
                            }
                        }
                    }
                }

                Ok(())
            })
    }
}
