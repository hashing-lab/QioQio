use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, InitializeResponse, McpServer,
    NewSessionRequest, PromptRequest, RequestPermissionRequest, RequestPermissionResponse,
    SessionConfigId, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigValueId, SessionId as AcpSessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, TextContent, ToolCallStatus,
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

pub(super) type ActiveToolMap = Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>;

/// Formats an ACP RPC error for the user. `authRequired` errors (e.g. pi-acp's
/// "Configure an API key or log in") are translated into an actionable login
/// notice instead of dumping the raw `authMethods` JSON blob into the transcript.
pub(super) fn format_acp_error(stage: &str, err: &agent_client_protocol::Error) -> String {
    if err.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED {
        let msg = err.message.trim().trim_end_matches('.');
        let mut out = String::from("external agent requires login");
        if !msg.is_empty() {
            out.push_str(": ");
            out.push_str(msg);
        }
        if let Some(cmd) = extract_terminal_login_hint(err.data.as_ref()) {
            out.push_str(". Open a terminal and run: `");
            out.push_str(&cmd);
            out.push_str("`, then retry.");
        } else {
            out.push_str(". Run the agent's login/API-key setup in a terminal, then retry.");
        }
        return format!("{stage}: {out}");
    }
    format!("{stage}: {err}")
}

/// Appends a bounded diagnostic excerpt from child `stderr` when an opaque ACP RPC
/// error fails outside `AUTH_REQUIRED` (for example a crashed subprocess masking a
/// missing Node built-in module or CLI panic behind `"Internal error"`).
pub(super) fn format_acp_error_with_stderr(
    stage: &str,
    err: &agent_client_protocol::Error,
    stderr_tail: &[String],
) -> String {
    let base = format_acp_error(stage, err);
    if err.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED || stderr_tail.is_empty() {
        return base;
    }

    let is_diagnostic = |line: &str| {
        line.contains("ERR_")
            || line.contains("Error")
            || line.contains("Exception")
            || line.contains("No such")
            || line.contains("failed")
            || line.contains("exited")
    };

    let mut picked: Vec<&str> = Vec::new();
    for line in stderr_tail {
        let trimmed = line.trim();
        if trimmed.is_empty() || !is_diagnostic(trimmed) {
            continue;
        }
        if !picked.contains(&trimmed) {
            picked.push(trimmed);
        }
    }
    if picked.is_empty() {
        for line in stderr_tail.iter().rev().take(2).collect::<Vec<_>>().into_iter().rev() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !picked.contains(&trimmed) {
                picked.push(trimmed);
            }
        }
    }
    if picked.is_empty() {
        return base;
    }
    if picked.len() > 2 {
        picked = picked[picked.len() - 2..].to_vec();
    }

    let mut excerpt = picked.join(" | ");
    const MAX_EXCERPT_CHARS: usize = 260;
    if excerpt.chars().count() > MAX_EXCERPT_CHARS {
        let keep = MAX_EXCERPT_CHARS.saturating_sub(1);
        excerpt = excerpt.chars().take(keep).collect();
        excerpt.push('…');
    }
    if base.contains(&excerpt) {
        return base;
    }
    format!("{base} (stderr: {excerpt})")
}

/// Extracts a concrete terminal-login command from `authRequired` error data:
/// the first `type: "terminal"` auth method, preferring the agent-provided
/// `_meta.terminal-auth` launch spec (`pi-acp --terminal-login` etc.).
fn extract_terminal_login_hint(data: Option<&serde_json::Value>) -> Option<String> {
    let methods = data?.get("authMethods")?.as_array()?;
    for method in methods {
        if method.get("type").and_then(serde_json::Value::as_str) != Some("terminal") {
            continue;
        }
        if let Some(launch) = method.pointer("/_meta/terminal-auth") {
            let command = launch.get("command")?.as_str()?;
            let args: Vec<&str> = launch
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
                .unwrap_or_default();
            let joined = format!("{} {}", command, args.join(" "));
            let joined = joined.trim();
            if !joined.is_empty() {
                return Some(joined.to_owned());
            }
        }
    }
    None
}

pub(super) fn extract_explicit_model(task: &AgentTask) -> Option<String> {
    let explicit = task
        .metadata
        .get("explicit_model")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let m = task.model.trim();
    if explicit && !m.is_empty() && !m.eq_ignore_ascii_case("default") {
        Some(m.to_owned())
    } else {
        None
    }
}

pub(super) fn resolve_model_config_id(
    config_options: Option<&[SessionConfigOption]>,
) -> SessionConfigId {
    if let Some(opts) = config_options {
        if let Some(opt) = opts
            .iter()
            .find(|o| matches!(o.category, Some(SessionConfigOptionCategory::Model)))
        {
            return opt.id.clone();
        }
        if let Some(opt) = opts
            .iter()
            .find(|o| o.id.0.as_ref().eq_ignore_ascii_case("model"))
        {
            return opt.id.clone();
        }
    }
    SessionConfigId::new("model")
}

/// Applies `session/set_config_option` for the model option, returning `true`
/// when the agent accepted the value. Failures stay non-fatal: agents without
/// model negotiation simply keep their default model.
pub(super) async fn apply_session_model_best_effort(
    cx: &ConnectionTo<Agent>,
    acp_session_id: &AcpSessionId,
    config_id: SessionConfigId,
    model: &str,
) -> bool {
    let req = SetSessionConfigOptionRequest::new(
        acp_session_id.clone(),
        config_id,
        SessionConfigOptionValue::ValueId {
            value: SessionConfigValueId::new(model.to_owned()),
        },
    );
    match cx.send_request(req).block_task().await {
        Ok(_) => true,
        Err(err) => {
            tracing::debug!(
                model = %model,
                error = %err,
                "ACP agent ignored or rejected session/set_config_option(model)"
            );
            false
        }
    }
}

/// Builds a sanitized capability snapshot from the `initialize` response and
/// the `session/new` config options. Only agent-declared metadata (protocol
/// version, agent info, capability flags, auth method ids/names/types, config
/// option ids) is recorded — never credentials or launch secrets — so it can
/// be persisted into the session event log as interop evidence.
pub(crate) fn capability_snapshot(
    init_resp: &InitializeResponse,
    config_options: Option<&[SessionConfigOption]>,
) -> serde_json::Value {
    let raw = serde_json::to_value(init_resp).unwrap_or_else(|_| json!({}));
    let auth_methods: Vec<serde_json::Value> = raw
        .get("authMethods")
        .and_then(serde_json::Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .map(|m| {
                    json!({
                        "id": m.get("id").cloned().unwrap_or(serde_json::Value::Null),
                        "name": m.get("name").cloned().unwrap_or(serde_json::Value::Null),
                        "type": m.get("type").cloned().unwrap_or(serde_json::Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let config_option_ids: Vec<String> = config_options
        .map(|opts| opts.iter().map(|o| o.id.0.to_string()).collect())
        .unwrap_or_default();
    let config_option_details: Vec<serde_json::Value> = config_options
        .map(|opts| opts.iter().map(sanitize_config_option).collect())
        .unwrap_or_default();
    json!({
        "protocolVersion": raw.get("protocolVersion").cloned().unwrap_or(serde_json::Value::Null),
        "agentInfo": raw.get("agentInfo").cloned().unwrap_or(serde_json::Value::Null),
        "agentCapabilities": raw.get("agentCapabilities").cloned().unwrap_or(serde_json::Value::Null),
        "authMethods": auth_methods,
        "sessionConfigOptions": config_option_ids,
        "sessionConfigOptionDetails": config_option_details,
    })
}

/// Sanitizes one ACP `SessionConfigOption` (supporting both flat and grouped select options)
/// so UIs can render live model / thought-level / mode selectors without ever leaking secrets.
fn sanitize_config_option(opt: &SessionConfigOption) -> serde_json::Value {
    let raw = serde_json::to_value(opt).unwrap_or_else(|_| json!({}));
    let mut flat_choices: Vec<serde_json::Value> = Vec::new();
    if let Some(options) = raw.get("options").and_then(serde_json::Value::as_array) {
        for item in options {
            if let Some(group_items) = item.get("options").and_then(serde_json::Value::as_array) {
                let group_name = item
                    .get("name")
                    .or_else(|| item.get("group"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                for choice in group_items {
                    if let Some(val) = choice.get("value").and_then(serde_json::Value::as_str) {
                        flat_choices.push(json!({
                            "value": val,
                            "name": choice.get("name").and_then(serde_json::Value::as_str).unwrap_or(val),
                            "description": choice.get("description").and_then(serde_json::Value::as_str),
                            "group": group_name,
                        }));
                    }
                }
            } else if let Some(val) = item.get("value").and_then(serde_json::Value::as_str) {
                flat_choices.push(json!({
                    "value": val,
                    "name": item.get("name").and_then(serde_json::Value::as_str).unwrap_or(val),
                    "description": item.get("description").and_then(serde_json::Value::as_str),
                    "group": serde_json::Value::Null,
                }));
            }
        }
    }
    json!({
        "id": raw.get("id").cloned().unwrap_or(serde_json::Value::Null),
        "name": raw.get("name").cloned().unwrap_or(serde_json::Value::Null),
        "category": raw.get("category").cloned().unwrap_or(serde_json::Value::Null),
        "currentValue": raw.get("currentValue").cloned().unwrap_or(serde_json::Value::Null),
        "options": flat_choices,
    })
}

/// Emits a capability-negotiation record on the dedicated `capability` stream
/// so real-adapter interop facts land in `events.jsonl`.
pub(super) fn emit_capability_event(
    stream_tx: &mpsc::UnboundedSender<StreamItem>,
    executor_id: &str,
    snapshot: serde_json::Value,
) {
    let _ = stream_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
        executor_id: executor_id.to_owned(),
        stream: "capability".to_owned(),
        content: snapshot.to_string(),
        is_final: false,
    }));
}

#[allow(clippy::too_many_lines)]
pub(super) fn dispatch_session_notification(
    notif: SessionNotification,
    notif_tx: &mpsc::UnboundedSender<StreamItem>,
    notif_exec_id: &str,
    notif_active_tools: &ActiveToolMap,
) {
    match notif.update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                let _ = notif_tx.send(StreamItem::TextChunk(text.clone()));
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "stdout".to_owned(),
                    content: text,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "thought".to_owned(),
                    content: text,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::UserMessageChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "user_echo".to_owned(),
                    content: text,
                    is_final: false,
                }));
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
                    Some((name, started)) => (Some(name), started.elapsed().as_millis() as u64),
                    None => (None, 0),
                };
                let tool_name = tcu
                    .fields
                    .name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .or(tracked_name)
                    .or_else(|| tcu.fields.title.clone().filter(|t| !t.trim().is_empty()))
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
                let summary =
                    serde_json::to_string(&tcu).unwrap_or_else(|_| "tool_call_update".to_owned());
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "tool_call_update".to_owned(),
                    content: summary,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::Plan(plan) => {
            let summary = serde_json::to_string(&plan).unwrap_or_else(|_| "plan".to_owned());
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "plan".to_owned(),
                content: summary,
                is_final: false,
            }));
        }
        SessionUpdate::PlanUpdate(plan_upd) => {
            let summary =
                serde_json::to_string(&plan_upd).unwrap_or_else(|_| "plan_update".to_owned());
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "plan_update".to_owned(),
                content: summary,
                is_final: false,
            }));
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
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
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
            }));
        }
        other => {
            if let Ok(raw) = serde_json::to_string(&other) {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "update".to_owned(),
                    content: raw,
                    is_final: false,
                }));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_prompt_turn(
    cx: &ConnectionTo<Agent>,
    acp_session_id: &AcpSessionId,
    prompt_text: String,
    inner_token: &CancellationToken,
    mut budget_rx: watch::Receiver<Option<String>>,
    inner_slot: &Arc<Mutex<RunResultSlot>>,
    wall_deadline: Option<tokio::time::Instant>,
    grace_ms: u64,
) {
    let prompt_req = PromptRequest::new(
        acp_session_id.clone(),
        vec![ContentBlock::Text(TextContent::new(prompt_text))],
    );
    let mut prompt_fut = std::pin::pin!(cx.send_request(prompt_req).block_task());
    tokio::select! {
        biased;
        _ = inner_token.cancelled() => {
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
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
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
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
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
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
                        let stderr_tail = guard.stderr_tail.clone();
                        guard.error = Some(format_acp_error_with_stderr(
                            "ACP prompt failed",
                            &err,
                            &stderr_tail,
                        ));
                    }
                }
            }
        }
    }
}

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
        let stderr_slot = Arc::clone(&result_slot);
        let agent = AcpAgent::new(
            AcpAgentConfig::new(&self.config.command)
                .args(self.config.args.clone())
                .envs(merged_env),
        )
        .with_debug(move |line, dir| {
            if matches!(dir, LineDirection::Stderr) {
                if let Ok(mut guard) = stderr_slot.lock() {
                    guard.push_stderr_line(line);
                }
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
        let explicit_model = extract_explicit_model(task);

        let inner_slot = Arc::clone(&result_slot);
        let inner_token = task_token.clone();
        let inner_budget_rx = budget_rx.clone();
        let grace_ms = self.config.cancel_grace_ms;

        Client
            .v1()
            .name("qioqio-harness")
            .on_receive_notification(
                async move |notif: SessionNotification, _cx: ConnectionTo<Agent>| {
                    dispatch_session_notification(notif, &notif_tx, &notif_exec_id, &notif_active_tools);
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
                let cap_tx = stream_tx.clone();
                let cap_exec_id = executor_id.clone();
                let init_fut = cx
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task();
                let init_resp = tokio::select! {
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
                emit_capability_event(
                    &cap_tx,
                    &cap_exec_id,
                    capability_snapshot(&init_resp, new_sess.config_options.as_deref()),
                );
                if let Some(ref model) = explicit_model {
                    let config_id = resolve_model_config_id(new_sess.config_options.as_deref());
                    let applied =
                        apply_session_model_best_effort(&cx, &acp_session_id, config_id, model)
                            .await;
                    emit_capability_event(
                        &cap_tx,
                        &cap_exec_id,
                        json!({ "type": "set_model", "model": model, "applied": applied }),
                    );
                }
                run_prompt_turn(
                    &cx,
                    &acp_session_id,
                    full_prompt,
                    &inner_token,
                    inner_budget_rx,
                    &inner_slot,
                    wall_deadline,
                    grace_ms,
                )
                .await;

                Ok(())
            })
    }
}

#[cfg(test)]
mod auth_error_tests {
    use agent_client_protocol::ErrorCode;
    use serde_json::json;

    use super::{format_acp_error, format_acp_error_with_stderr};

    fn pi_style_auth_required() -> agent_client_protocol::Error {
        let mut err = agent_client_protocol::Error::auth_required();
        err.message = "Configure an API key or log in with an OAuth provider.".to_owned();
        err.data = Some(json!({
            "authMethods": [{
                "id": "pi_terminal_login",
                "name": "Launch pi in the terminal",
                "description": "Start pi in an interactive terminal to configure API keys or login",
                "type": "terminal",
                "args": ["--terminal-login"],
                "env": {},
                "_meta": {
                    "terminal-auth": {
                        "command": "/usr/bin/node",
                        "args": ["/path/to/pi-acp/dist/index.js", "--terminal-login"]
                    }
                }
            }]
        }));
        err
    }

    #[test]
    fn auth_required_translates_to_actionable_login_notice() {
        let err = pi_style_auth_required();
        let out = format_acp_error("ACP connection failed", &err);
        assert!(out.contains("requires login"), "out={out}");
        assert!(out.contains("Configure an API key"), "out={out}");
        assert!(!out.contains(".."), "out={out}");
        // The concrete terminal command is surfaced…
        assert!(
            out.contains("/usr/bin/node /path/to/pi-acp/dist/index.js --terminal-login"),
            "out={out}"
        );
        // …and the raw authMethods JSON blob is NOT dumped.
        assert!(!out.contains("authMethods"), "out={out}");
        assert!(!out.contains("Launch pi in the terminal"), "out={out}");
        assert!(!out.contains("\"type\""), "out={out}");
    }

    #[test]
    fn auth_required_without_terminal_meta_still_actionable() {
        let mut err = agent_client_protocol::Error::auth_required();
        err.message = "auth needed".to_owned();
        err.data = Some(json!({ "authMethods": [{ "type": "oauth", "id": "x" }] }));
        let out = format_acp_error("ACP prompt failed", &err);
        assert!(out.contains("requires login"), "out={out}");
        assert!(out.contains("login/API-key setup"), "out={out}");
    }

    #[test]
    fn non_auth_errors_keep_their_raw_format() {
        let mut err = agent_client_protocol::Error::internal_error();
        err.message = "boom".to_owned();
        assert_eq!(
            format_acp_error("ACP connection failed", &err),
            "ACP connection failed: boom"
        );
        assert_eq!(ErrorCode::AUTH_REQUIRED.value(), -32000);
    }

    #[test]
    fn format_acp_error_with_stderr_appends_diagnostic_excerpt_for_opaque_errors() {
        let mut err = agent_client_protocol::Error::internal_error();
        err.message = "Internal error: {\"details\":\"backend generation changed during create\"}"
            .to_owned();

        // Empty stderr preserves exact base message
        assert_eq!(
            format_acp_error_with_stderr("ACP prompt failed", &err, &[]),
            format_acp_error("ACP prompt failed", &err)
        );

        // Diagnostic stderr lines are surfaced
        let stderr = vec![
            "[zcode-acp] backend: stderr| Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite".to_owned(),
            "[zcode-acp] backend: stderr|     at Module._load (node:internal/modules/cjs/loader:978:13)".to_owned(),
            "[zcode-acp] backend: zcode exited code=1 signal=null".to_owned(),
        ];
        let enriched = format_acp_error_with_stderr("ACP prompt failed", &err, &stderr);
        assert!(enriched.contains("node:sqlite"), "enriched={enriched}");
        assert!(enriched.contains("zcode exited code=1"), "enriched={enriched}");
        assert!(enriched.contains("(stderr: "), "enriched={enriched}");

        // AUTH_REQUIRED stays clean and does not dump raw stderr
        let auth_err = pi_style_auth_required();
        assert_eq!(
            format_acp_error_with_stderr("ACP prompt failed", &auth_err, &stderr),
            format_acp_error("ACP prompt failed", &auth_err)
        );
    }
}
