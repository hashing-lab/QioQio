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

/// Runs authoritative `qioqio-harness compact --session-dir <dir> --json` against the active
/// session event log without mutating historical records.
pub fn run_harness_compact_blocking(
    harness_bin: &Path,
    session_dir: &Path,
    workdir: &Path,
    target_tokens: Option<usize>,
    request_id: Option<&str>,
    extra_env: &[(String, String)],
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
    if let Some(target) = target_tokens {
        cmd.arg("--target-tokens").arg(target.to_string());
    }
    if let Some(req_id) = request_id {
        cmd.arg("--request-id").arg(req_id);
    }
    let out = cmd.output().map_err(|e| {
        CompactionInvokeError::DefinitiveRejection(format!(
            "failed launching {}: {e}",
            harness_bin.display()
        ))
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
}

/// Read-only authoritative runtime projection recovered from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionLineageProjection {
    pub compactions: Vec<SessionCompactionRecord>,
    pub active_context_tokens_est: Option<u64>,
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
    let mut active: Vec<qioqio_core::ChatMessage> = Vec::new();
    let mut compactions = Vec::new();
    for (idx, env) in lineage.iter().enumerate() {
        match &env.payload {
            qioqio_core::EventPayload::CompactionCheckpoint {
                summary,
                pruned_up_to,
                kept_messages,
                request_id,
                ..
            } => {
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
                });
            }
            other => push_active_msg_from_event(other, &mut active),
        }
    }
    let active_context_tokens_est = (!active.is_empty())
        .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
    let last_request_input_tokens = lineage.iter().rev().find_map(|env| match &env.payload {
        qioqio_core::EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
            Some(usage.input_tokens)
        }
        _ => None,
    });
    let last_user_idx = lineage
        .iter()
        .rposition(|env| matches!(env.payload, qioqio_core::EventPayload::UserInput { .. }))
        .unwrap_or(0);
    let turn_input_sum: u64 = lineage[last_user_idx..]
        .iter()
        .filter_map(|env| match &env.payload {
            qioqio_core::EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
                Some(usage.input_tokens)
            }
            _ => None,
        })
        .sum();
    let last_turn_input_tokens = (turn_input_sum > 0).then_some(turn_input_sum);
    Some(SessionLineageProjection {
        compactions,
        active_context_tokens_est,
        last_request_input_tokens,
        last_turn_input_tokens,
    })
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
