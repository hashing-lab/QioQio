use super::*;

/// Structured result parsed from `qioqio-harness compact --json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct HarnessCompactOutcome {
    pub compacted: bool,
    pub checkpoint_event_id: Option<String>,
    pub pruned_up_to: Option<String>,
    pub summary: Option<String>,
    pub before_messages: usize,
    pub after_messages: usize,
    pub kept_messages_count: usize,
    pub before_estimated_tokens: u64,
    pub after_estimated_tokens: u64,
    pub reason: Option<String>,
    #[serde(default)]
    pub idempotent_replay: bool,
}

/// Classifies a local `qioqio-harness compact` invocation error so Desktop can distinguish
/// definitive pre-commit rejection from an unconfirmed/unknown outcome (e.g. lost stdout JSON or
/// signal termination) and retain the original `request_id` for idempotent retry/reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactionInvokeError {
    DefinitiveRejection(String),
    UnknownOutcome(String),
}

impl CompactionInvokeError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::DefinitiveRejection(m) | Self::UnknownOutcome(m) => m.as_str(),
        }
    }
}

/// Optional profile/provider/model routing forwarded to `qioqio-harness compact` so manual
/// Desktop compaction can run Hybrid LLM semantic synthesis against the active thread's model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessCompactRouting<'a> {
    pub profile: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
}

const HARNESS_COMPACT_TIMEOUT: Duration = Duration::from_secs(90);

/// Runs authoritative `qioqio-harness compact --session-dir <dir> --json` against the active
/// session event log without mutating historical records.
pub fn run_harness_compact_blocking(
    harness_bin: &Path,
    session_dir: &Path,
    workdir: &Path,
    target_tokens: Option<usize>,
    request_id: Option<&str>,
    routing: HarnessCompactRouting<'_>,
    extra_env: &[(String, String)],
) -> Result<HarnessCompactOutcome, CompactionInvokeError> {
    run_harness_compact_blocking_with_timeout(
        harness_bin,
        session_dir,
        workdir,
        target_tokens,
        request_id,
        routing,
        extra_env,
        HARNESS_COMPACT_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_harness_compact_blocking_with_timeout(
    harness_bin: &Path,
    session_dir: &Path,
    workdir: &Path,
    target_tokens: Option<usize>,
    request_id: Option<&str>,
    routing: HarnessCompactRouting<'_>,
    extra_env: &[(String, String)],
    timeout: Duration,
) -> Result<HarnessCompactOutcome, CompactionInvokeError> {
    let mut cmd = std::process::Command::new(harness_bin);
    cmd.env("PATH", enriched_gui_path());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.arg("compact")
        .arg("--session-dir")
        .arg(session_dir)
        .arg("--workdir")
        .arg(workdir)
        .arg("--json");
    if let Some(profile) = routing.profile.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--profile").arg(profile);
    }
    if let Some(provider) = routing.provider.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--provider").arg(provider);
    }
    if let Some(model) = routing.model.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--model").arg(model);
    }
    if let Some(target) = target_tokens {
        cmd.arg("--target-tokens").arg(target.to_string());
    }
    if let Some(req_id) = request_id {
        cmd.arg("--request-id").arg(req_id);
    }
    let out = process::run_command_output_bounded(&mut cmd, timeout).map_err(|err| match err {
        process::BoundedCommandError::Spawn(e) => CompactionInvokeError::DefinitiveRejection(
            format!("failed launching {}: {e}", harness_bin.display()),
        ),
        process::BoundedCommandError::TimedOut(limit) => CompactionInvokeError::UnknownOutcome(
            format!(
                "qioqio-harness compact timed out after {}s (outcome unconfirmed)",
                limit.as_secs().max(1)
            ),
        ),
        process::BoundedCommandError::Io(e) => CompactionInvokeError::UnknownOutcome(format!(
            "qioqio-harness compact wait error (outcome unconfirmed): {e}"
        )),
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Signal termination (no exit code) or silent exit cannot guarantee whether runtime
        // committed before exit -> treat as unknown outcome so retry reuses `request_id`.
        if out.status.code().is_none() || stderr.is_empty() {
            return Err(CompactionInvokeError::UnknownOutcome(if stderr.is_empty() {
                format!(
                    "qioqio-harness compact terminated without diagnostic (status {:?})",
                    out.status.code()
                )
            } else {
                stderr
            }));
        }
        return Err(CompactionInvokeError::DefinitiveRejection(stderr));
    }
    serde_json::from_slice::<HarnessCompactOutcome>(&out.stdout).map_err(|e| {
        CompactionInvokeError::UnknownOutcome(format!(
            "compaction response could not be parsed (outcome unconfirmed): {e}"
        ))
    })
}

/// Authoritative compaction checkpoint record projected from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCompactionRecord {
    pub checkpoint_event_id: String,
    pub request_id: Option<String>,
    pub summary: String,
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_estimated_tokens: Option<u64>,
    pub after_estimated_tokens: Option<u64>,
    pub timestamp: String,
    /// `true` when subsequent turn activity (user input, tool calls, or model output)
    /// exists in active lineage after this compaction checkpoint.
    pub has_following_activity: bool,
}

/// Compact tool call/result projected from an external/headless turn in `events.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProjectedToolEntry {
    pub call_id: String,
    pub tool_name: String,
    pub kind: crate::domain::ToolKind,
    pub target: String,
    pub summary: String,
    pub detail_output: String,
    pub is_error: bool,
    pub has_result: bool,
    pub duration_ms: u64,
}

/// Chronological segment captured from `events.jsonl` so crash/restart recovery preserves
/// interleaved reasoning, tool calls, and assistant prose in exact execution order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionProjectedSegment {
    Thinking(String),
    ToolCall(String),
    Markdown(String),
}

/// Complete or interrupted user->assistant turn projected read-only from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProjectedTurn {
    pub user_event_id: String,
    pub last_event_id: String,
    pub user_text: String,
    pub user_timestamp: String,
    pub user_timestamp_ms: i64,
    pub assistant_markdown: String,
    pub thinking_text: Option<String>,
    pub model_id: Option<String>,
    pub tools: Vec<SessionProjectedToolEntry>,
    pub segments: Vec<SessionProjectedSegment>,
    pub interrupted_in_flight: bool,
    pub last_timestamp_ms: i64,
    pub last_timestamp_hhmm: String,
}

impl SessionProjectedTurn {
    #[must_use]
    pub fn has_assistant_content(&self) -> bool {
        !self.assistant_markdown.trim().is_empty()
            || !self.tools.is_empty()
            || self
                .thinking_text
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
    }
}

/// Read-only authoritative runtime projection recovered from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionLineageProjection {
    pub head_event_id: Option<String>,
    pub lineage_event_ids: Vec<String>,
    pub compactions: Vec<SessionCompactionRecord>,
    pub turns: Vec<SessionProjectedTurn>,
    /// `true` when the latest active lineage ended mid-turn (e.g., pending `UserInput`,
    /// `ModelRequest`, `ToolCall`, or `ToolResult` without a concluding assistant reply).
    pub tail_interrupted_in_flight: bool,
    pub active_context_tokens_est: Option<u64>,
    /// Context window capacity reported directly by an ACP runtime's `usage_update` (`size`).
    pub reported_context_limit_tokens: Option<u64>,
    /// Optional per-category context breakdown (e.g. CodeBuddy `usageByCategory`).
    pub usage_by_category: Vec<(String, u64)>,
    /// Prompt input tokens from the single latest model request in active lineage.
    pub last_request_input_tokens: Option<u64>,
    /// Cumulative prompt input tokens summed across all model requests in the latest turn.
    pub last_turn_input_tokens: Option<u64>,
}

/// Reads active lineage from `<session_dir>/events.jsonl` strictly read-only to recover committed
/// runtime compaction checkpoints and truthful active-context / request-vs-turn token usage.
#[must_use]
pub fn read_session_lineage_projection(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
) -> Option<SessionLineageProjection> {
    let log_path = session_dir.join("events.jsonl");
    if !log_path.is_file() {
        return None;
    }
    let log = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path).ok()?;
    let lineage = rt.block_on(async {
        let head = qioqio_core::EventLog::head(&log).await.ok()??;
        qioqio_core::EventLog::lineage(&log, &head).await.ok()
    })?;
    if lineage.is_empty() {
        return Some(SessionLineageProjection::default());
    }
    let head_event_id = lineage.last().map(|env| env.id.as_str().to_owned());
    let lineage_event_ids: Vec<String> = lineage
        .iter()
        .map(|env| env.id.as_str().to_owned())
        .collect();
    let mut active: Vec<qioqio_core::ChatMessage> = Vec::new();
    let mut compactions = Vec::new();
    let mut turns: Vec<SessionProjectedTurn> = Vec::new();
    let mut current_turn: Option<SessionProjectedTurn> = None;
    let flush_turn =
        |slot: &mut Option<SessionProjectedTurn>, out: &mut Vec<SessionProjectedTurn>| {
            // Preserve every UserInput turn in 1:1 positional alignment with `events.jsonl`
            // (including turns killed before the first model/tool response) so identical
            // repeated prompts cannot steal a later turn's assistant output during recovery.
            if let Some(turn) = slot.take() {
                out.push(turn);
            }
        };
    for (idx, env) in lineage.iter().enumerate() {
        match &env.payload {
            qioqio_core::EventPayload::UserInput { content, .. } => {
                flush_turn(&mut current_turn, &mut turns);
                let ts_ms = env.timestamp.timestamp_millis();
                current_turn = Some(SessionProjectedTurn {
                    user_event_id: env.id.as_str().to_owned(),
                    last_event_id: env.id.as_str().to_owned(),
                    user_text: content.clone(),
                    user_timestamp: env
                        .timestamp
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    user_timestamp_ms: ts_ms,
                    assistant_markdown: String::new(),
                    thinking_text: None,
                    model_id: None,
                    tools: Vec::new(),
                    segments: Vec::new(),
                    interrupted_in_flight: true,
                    last_timestamp_ms: ts_ms,
                    last_timestamp_hhmm: env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string(),
                });
                push_active_msg_from_event(&env.payload, &mut active);
            }
            qioqio_core::EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                if let Some(turn) = current_turn.as_mut() {
                    let target = extract_projected_tool_target(arguments);
                    let cid = call_id.as_str().to_owned();
                    if !turn.tools.iter().any(|t| t.call_id == cid) {
                        turn.tools.push(SessionProjectedToolEntry {
                            call_id: cid.clone(),
                            tool_name: tool_name.clone(),
                            kind: super::decode::tool_kind_from_name(tool_name),
                            target,
                            summary: String::new(),
                            detail_output: String::new(),
                            is_error: false,
                            has_result: false,
                            duration_ms: 0,
                        });
                        turn.segments.push(SessionProjectedSegment::ToolCall(cid));
                    }
                    turn.interrupted_in_flight = true;
                    turn.last_event_id = env.id.as_str().to_owned();
                    turn.last_timestamp_ms = env.timestamp.timestamp_millis();
                    turn.last_timestamp_hhmm = env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string();
                }
                push_active_msg_from_event(&env.payload, &mut active);
            }
            qioqio_core::EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                duration_ms,
            } => {
                if let Some(turn) = current_turn.as_mut() {
                    let cid = call_id.as_str();
                    let detail: String = output.content.chars().take(8192).collect();
                    let summary = output
                        .content
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .map(|l| l.chars().take(160).collect::<String>())
                        .unwrap_or_default();
                    if let Some(existing) = turn.tools.iter_mut().find(|t| t.call_id == cid) {
                        existing.is_error = output.is_error;
                        existing.has_result = true;
                        existing.duration_ms = *duration_ms;
                        existing.summary = summary;
                        existing.detail_output = detail;
                    } else {
                        turn.tools.push(SessionProjectedToolEntry {
                            call_id: cid.to_owned(),
                            tool_name: tool_name.clone(),
                            kind: super::decode::tool_kind_from_name(tool_name),
                            target: String::new(),
                            summary,
                            detail_output: detail,
                            is_error: output.is_error,
                            has_result: true,
                            duration_ms: *duration_ms,
                        });
                        turn.segments
                            .push(SessionProjectedSegment::ToolCall(cid.to_owned()));
                    }
                    turn.interrupted_in_flight = true;
                    turn.last_event_id = env.id.as_str().to_owned();
                    turn.last_timestamp_ms = env.timestamp.timestamp_millis();
                    turn.last_timestamp_hhmm = env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string();
                }
                push_active_msg_from_event(&env.payload, &mut active);
            }
            qioqio_core::EventPayload::ModelResponse {
                model,
                content,
                reasoning_content,
                ..
            } => {
                if let Some(turn) = current_turn.as_mut() {
                    if !model.trim().is_empty() {
                        turn.model_id = Some(model.clone());
                    }
                    if let Some(think) = reasoning_content
                        && !think.trim().is_empty()
                    {
                        let trimmed = think.trim();
                        match turn.thinking_text.as_mut() {
                            Some(buf) => {
                                buf.push_str("\n\n");
                                buf.push_str(trimmed);
                            }
                            None => turn.thinking_text = Some(trimmed.to_owned()),
                        }
                        turn.segments
                            .push(SessionProjectedSegment::Thinking(trimmed.to_owned()));
                    }
                    if !content.trim().is_empty() {
                        let trimmed = content.trim();
                        if !turn.assistant_markdown.is_empty() {
                            turn.assistant_markdown.push_str("\n\n");
                        }
                        turn.assistant_markdown.push_str(trimmed);
                        turn.segments
                            .push(SessionProjectedSegment::Markdown(trimmed.to_owned()));
                    }
                    // A text-bearing ModelResponse concludes the turn unless followed by ToolCall/ModelRequest.
                    turn.interrupted_in_flight = content.trim().is_empty();
                    turn.last_event_id = env.id.as_str().to_owned();
                    turn.last_timestamp_ms = env.timestamp.timestamp_millis();
                    turn.last_timestamp_hhmm = env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string();
                }
                push_active_msg_from_event(&env.payload, &mut active);
            }
            qioqio_core::EventPayload::ExternalAgentOutput {
                stream,
                content,
                is_final: true,
                ..
            } if stream == "stdout" => {
                if let Some(turn) = current_turn.as_mut()
                    && !content.trim().is_empty()
                {
                    let trimmed = content.trim();
                    if !turn.assistant_markdown.is_empty() {
                        turn.assistant_markdown.push_str("\n\n");
                    }
                    turn.assistant_markdown.push_str(trimmed);
                    turn.segments
                        .push(SessionProjectedSegment::Markdown(trimmed.to_owned()));
                    turn.interrupted_in_flight = false;
                    turn.last_event_id = env.id.as_str().to_owned();
                    turn.last_timestamp_ms = env.timestamp.timestamp_millis();
                    turn.last_timestamp_hhmm = env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string();
                }
                push_active_msg_from_event(&env.payload, &mut active);
            }
            qioqio_core::EventPayload::CompactionCheckpoint {
                summary,
                pruned_up_to,
                kept_messages,
                request_id,
                ..
            } => {
                flush_turn(&mut current_turn, &mut turns);
                let before_messages = active.len();
                let before_estimated_tokens = (!active.is_empty())
                    .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
                active.clear();
                active.push(qioqio_core::ChatMessage::system(format!(
                    "Compaction summary:\n{summary}"
                )));
                if !kept_messages.is_empty() {
                    active.extend(kept_messages.iter().cloned());
                } else if let Some(pos) = lineage[..idx].iter().position(|e| &e.id == pruned_up_to) {
                    for ev in &lineage[pos + 1..idx] {
                        push_active_msg_from_event(&ev.payload, &mut active);
                    }
                }
                let after_messages = active.len();
                let after_estimated_tokens = (!active.is_empty())
                    .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
                let has_following_activity = lineage[idx + 1..].iter().any(|later| {
                    matches!(
                        &later.payload,
                        qioqio_core::EventPayload::UserInput { .. }
                            | qioqio_core::EventPayload::ModelResponse { .. }
                            | qioqio_core::EventPayload::ToolCall { .. }
                            | qioqio_core::EventPayload::ToolResult { .. }
                    ) || matches!(
                        &later.payload,
                        qioqio_core::EventPayload::ExternalAgentOutput { stream, content, .. }
                            if matches!(stream.as_str(), "stdout" | "thought")
                                && !content.trim().is_empty()
                    )
                });
                compactions.push(SessionCompactionRecord {
                    checkpoint_event_id: env.id.as_str().to_owned(),
                    request_id: request_id.clone(),
                    summary: summary.clone(),
                    before_messages,
                    after_messages,
                    before_estimated_tokens,
                    after_estimated_tokens,
                    timestamp: env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string(),
                    has_following_activity,
                });
            }
            other => {
                if let Some(turn) = current_turn.as_mut()
                    && matches!(
                        other,
                        qioqio_core::EventPayload::ModelRequest { .. }
                            | qioqio_core::EventPayload::SteeringInject { .. }
                    )
                {
                    turn.interrupted_in_flight = true;
                }
                push_active_msg_from_event(other, &mut active);
            }
        }
    }
    let tail_interrupted_in_flight = current_turn
        .as_ref()
        .is_some_and(|t| t.interrupted_in_flight);
    flush_turn(&mut current_turn, &mut turns);
    let last_native_model_idx = lineage.iter().rposition(|env| {
        matches!(env.payload, qioqio_core::EventPayload::ModelResponse { .. })
            && !matches!(env.executor_kind, qioqio_core::ExecutorKind::Acp { .. })
    });
    let mut latest_acp_usage_idx: Option<usize> = None;
    let mut latest_acp_context_used: Option<u64> = None;
    let mut reported_context_limit_tokens: Option<u64> = None;
    let mut usage_by_category: Vec<(String, u64)> = Vec::new();
    let mut latest_acp_request_input: Option<u64> = None;
    let mut acp_turn_input_sum: u64 = 0;

    let last_user_idx = lineage
        .iter()
        .rposition(|env| matches!(env.payload, qioqio_core::EventPayload::UserInput { .. }))
        .unwrap_or(0);

    for (idx, env) in lineage.iter().enumerate() {
        if let qioqio_core::EventPayload::ExternalAgentOutput {
            stream, content, ..
        } = &env.payload
            && stream == "usage"
            && let Ok(val) = serde_json::from_str::<Value>(content)
        {
            latest_acp_usage_idx = Some(idx);
            if let Some(used) = val
                .get("context_used")
                .or_else(|| val.get("used"))
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
            {
                latest_acp_context_used = Some(used);
            }
            if let Some(size) = val
                .get("size")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
            {
                reported_context_limit_tokens = Some(size);
            }
            if let Some(cat_val) = val.get("usage_by_category") {
                let parsed = super::decode::parse_usage_by_category(cat_val);
                if !parsed.is_empty() {
                    usage_by_category = parsed;
                }
            }
            let is_provider = val
                .get("is_provider_usage")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let in_tok = val
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if is_provider && in_tok > 0 {
                latest_acp_request_input = Some(in_tok);
                if idx >= last_user_idx {
                    acp_turn_input_sum = acp_turn_input_sum.saturating_add(in_tok);
                }
            }
        }
    }

    let acp_is_latest = match (latest_acp_usage_idx, last_native_model_idx) {
        (Some(acp_i), Some(nat_i)) => acp_i > nat_i,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let native_active_est = (!active.is_empty())
        .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
    let active_context_tokens_est = if acp_is_latest {
        latest_acp_context_used.or(native_active_est)
    } else {
        native_active_est
    };
    let native_last_request_input = lineage.iter().rev().find_map(|env| match &env.payload {
        qioqio_core::EventPayload::ModelResponse { usage, .. }
            if usage.input_tokens > 0
                && !matches!(env.executor_kind, qioqio_core::ExecutorKind::Acp { .. }) =>
        {
            Some(usage.input_tokens)
        }
        _ => None,
    });
    let last_request_input_tokens = if acp_is_latest {
        latest_acp_request_input.or(native_last_request_input)
    } else {
        native_last_request_input.or(latest_acp_request_input)
    };
    let turn_input_sum: u64 = lineage[last_user_idx..]
        .iter()
        .filter_map(|env| match &env.payload {
            qioqio_core::EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
                Some(usage.input_tokens)
            }
            _ => None,
        })
        .sum();
    let last_turn_input_tokens = if turn_input_sum > 0 {
        Some(turn_input_sum)
    } else if acp_turn_input_sum > 0 {
        Some(acp_turn_input_sum)
    } else {
        None
    };
    Some(SessionLineageProjection {
        head_event_id,
        lineage_event_ids,
        compactions,
        turns,
        tail_interrupted_in_flight,
        active_context_tokens_est,
        reported_context_limit_tokens,
        usage_by_category,
        last_request_input_tokens,
        last_turn_input_tokens,
    })
}

fn extract_projected_tool_target(args: &Value) -> String {
    for key in ["path", "file_path", "command", "query", "pattern", "url", "target"] {
        if let Some(val) = args.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.chars().take(96).collect();
            }
        }
    }
    String::new()
}

/// Estimates active model-context tokens from `<session_dir>/events.jsonl` lineage,
/// respecting the latest `CompactionCheckpoint` (`summary` + `kept_messages`).
#[must_use]
pub fn estimate_session_active_context_tokens(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
) -> Option<u64> {
    read_session_lineage_projection(rt, session_dir).and_then(|p| p.active_context_tokens_est)
}

fn push_active_msg_from_event(
    payload: &qioqio_core::EventPayload,
    out: &mut Vec<qioqio_core::ChatMessage>,
) {
    match payload {
        qioqio_core::EventPayload::UserInput { content, .. }
        | qioqio_core::EventPayload::SteeringInject { content, .. } => {
            out.push(qioqio_core::ChatMessage::user(content.clone()));
        }
        qioqio_core::EventPayload::ModelResponse {
            content,
            reasoning_content,
            tool_calls,
            opaque_state,
            ..
        } => {
            let mut msg = if tool_calls.is_empty() {
                qioqio_core::ChatMessage::assistant(content.clone())
            } else {
                qioqio_core::ChatMessage::assistant_tool_calls(content.clone(), tool_calls.clone())
            };
            msg.reasoning_content = reasoning_content.clone();
            msg.opaque_state = opaque_state.clone();
            out.push(msg);
        }
        qioqio_core::EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => {
            out.push(qioqio_core::ChatMessage::tool_result(
                call_id.clone(),
                tool_name.clone(),
                output.content.clone(),
            ));
        }
        qioqio_core::EventPayload::ExternalAgentOutput {
            stream,
            content,
            is_final: true,
            ..
        } if stream == "stdout" && !content.trim().is_empty() => {
            out.push(qioqio_core::ChatMessage::assistant(content.clone()));
        }
        _ => {}
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn compact_invocation_timeout_returns_unknown_outcome_and_unblocks_caller() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_bin = dir.path().join("fake-harness");
        std::fs::write(&fake_bin, "#!/bin/sh\nsleep 30\n").expect("write fake harness");
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake harness");

        let started = std::time::Instant::now();
        let err = run_harness_compact_blocking_with_timeout(
            &fake_bin,
            dir.path(),
            dir.path(),
            None,
            Some("req-timeout-1"),
            HarnessCompactRouting::default(),
            &[],
            Duration::from_millis(250),
        )
        .expect_err("hung compact process must time out");

        assert!(
            matches!(err, CompactionInvokeError::UnknownOutcome(ref msg) if msg.contains("timed out")),
            "expected UnknownOutcome timeout so request_id is retained for retry, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout must return promptly without waiting for child sleep"
        );
    }
}
