use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use qioqio_core::{
    AgentRunOutcome, EventId, EventPayload, LlmStreamChunk, ModelStreamUpdate, SessionState,
};
use qioqio_plugins::LivenessTracker;
use qioqio_plugins::m10_safety_guard::{Redactor, redaction::is_sensitive_env_key};
use qioqio_plugins::state_bridge::consts::DEFAULT_LIVENESS_HEARTBEAT_INTERVAL_SECS;
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::exec_run::exec_run_inner;
use crate::commands::RunArgs;
use crate::interactive::turn_exec::NativeStreamObserver;
use crate::policy::SecretRedactor;

pub async fn exec_run_stream_json(args: RunArgs) -> Result<AgentRunOutcome> {
    let resume_log = args.resume.clone();
    exec_run_stream_json_inner(args, resume_log, true, false).await
}

pub async fn exec_run_stream_json_with_resume(
    args: RunArgs,
    resume_log: Option<std::path::PathBuf>,
) -> Result<AgentRunOutcome> {
    // Conversational `chat --print --output-format stream-json` matches interactive `chat`:
    // skip M07 stop verification on pure Q&A turns that performed no writes.
    let effective_resume = resume_log.or_else(|| args.resume.clone());
    exec_run_stream_json_inner(args, effective_resume, false, false).await
}

pub async fn exec_run_stream_json_with_resume_continue(
    args: RunArgs,
    resume_log: Option<std::path::PathBuf>,
    resume_continue: bool,
) -> Result<AgentRunOutcome> {
    let effective_resume = resume_log.or_else(|| args.resume.clone());
    exec_run_stream_json_inner(args, effective_resume, true, resume_continue).await
}

async fn exec_run_stream_json_inner(
    args: RunArgs,
    resume_log: Option<std::path::PathBuf>,
    run_stop_without_writes: bool,
    resume_continue: bool,
) -> Result<AgentRunOutcome> {
    let (started_tx, started_rx) = oneshot::channel();
    let (finished_tx, finished_rx) = oneshot::channel();
    let run = async {
        let outcome = exec_run_inner(
            args,
            resume_log,
            Some(started_tx),
            run_stop_without_writes,
            resume_continue,
        )
        .await;
        let _ = finished_tx.send(());
        outcome
    };
    let write = async {
        let Ok(output) = started_rx.await else {
            return Ok(None);
        };
        output.write_deltas(finished_rx).await.map(Some)
    };
    let (outcome, output) = tokio::join!(run, write);
    let outcome = outcome?;
    if let Some((redactor, safety_redactor, final_scenario)) = output? {
        let result = redactor.redact_value(serde_json::to_value(&outcome)?);
        let result = safety_redactor.redact_value(result).await;
        write_line(&json!({
            "type": "final_result",
            "scenario": final_scenario,
            "result": result,
        }))?;
    }
    Ok(outcome)
}

pub(super) struct StreamJson {
    observer: NativeStreamObserver,
    redactor: SecretRedactor,
    safety_redactor: Redactor,
    initial_scenario: String,
    liveness: Arc<LivenessTracker>,
    heartbeat_interval: Duration,
}

impl StreamJson {
    pub(super) fn observe(
        session: Arc<dyn SessionState>,
        workspace_secrets: Vec<String>,
        credential_secrets: &[String],
        initial_scenario: String,
        liveness: Arc<LivenessTracker>,
    ) -> (Arc<dyn SessionState>, Self) {
        // Stdout stays redacted even when the session profile disables M10 output redaction.
        let redactor = SecretRedactor::from_profile(&ProfileConfig::default(), workspace_secrets);
        redactor.register_explicit_secrets(credential_secrets.iter().cloned());
        redactor.add_literals(
            std::env::vars().filter_map(|(key, value)| is_sensitive_env_key(&key).then_some(value)),
        );
        let (session, observer) = NativeStreamObserver::wrap(session);
        (
            session,
            Self {
                observer,
                redactor,
                safety_redactor: Redactor::new(&[]),
                initial_scenario,
                liveness,
                heartbeat_interval: Duration::from_secs(DEFAULT_LIVENESS_HEARTBEAT_INTERVAL_SECS),
            },
        )
    }

    async fn write_deltas(
        self,
        finished: oneshot::Receiver<()>,
    ) -> Result<(SecretRedactor, Redactor, String)> {
        let Self {
            observer,
            redactor,
            safety_redactor,
            initial_scenario,
            liveness,
            heartbeat_interval,
        } = self;

        let mut attempts = HashMap::new();
        let mut active_scenario = initial_scenario;
        let last_stdout_emit = std::cell::Cell::new(Instant::now());
        let last_reported_pulses = std::cell::Cell::new(liveness.snapshot().total_pulses());
        observer
            .forward_with_persisted_and_tick(
                finished,
                &redactor,
                &safety_redactor,
                Some(heartbeat_interval),
                |request_id, update| {
                    last_stdout_emit.set(Instant::now());
                    last_reported_pulses.set(liveness.snapshot().total_pulses());
                    write_model_update(&mut attempts, request_id, update)
                },
                |env| {
                    if let Some(scenario) = write_persisted_event(env.payload, &redactor, true)? {
                        active_scenario = scenario;
                    }
                    last_stdout_emit.set(Instant::now());
                    last_reported_pulses.set(liveness.snapshot().total_pulses());
                    Ok(())
                },
                || {
                    let snap = liveness.snapshot();
                    let pulses = snap.total_pulses();
                    // Emit transient liveness pulse ONLY when stdout has been quiet AND real
                    // upstream I/O pulses advanced (true deadlocks emit zero heartbeats).
                    if last_stdout_emit.get().elapsed() >= heartbeat_interval
                        && pulses > last_reported_pulses.get()
                    {
                        last_reported_pulses.set(pulses);
                        last_stdout_emit.set(Instant::now());
                        write_line(&heartbeat_json(snap))?;
                    }
                    Ok(())
                },
            )
            .await?;
        Ok((redactor, safety_redactor, active_scenario))
    }
}

pub(crate) fn heartbeat_json(snap: qioqio_plugins::LivenessSnapshot) -> Value {
    json!({
        "type": "heartbeat",
        "stream_deltas": snap.stream_deltas,
        "tool_io_pulses": snap.tool_io_pulses,
        "in_flight_llm": snap.in_flight_llm,
        "in_flight_tools": snap.in_flight_tools,
    })
}

pub(crate) fn write_model_update(
    attempts: &mut HashMap<EventId, u64>,
    request_id: EventId,
    update: ModelStreamUpdate,
) -> Result<()> {
    let ModelStreamUpdate::Delta(chunk) = update else {
        *attempts.entry(request_id).or_insert(0u64) += 1;
        return Ok(());
    };
    let request = request_id.as_str();
    let attempt = attempts.get(&request_id).copied().unwrap_or(0);
    let line = match chunk {
        LlmStreamChunk::TextDelta(delta) => json!({
            "type": "text_delta", "request_id": request, "attempt": attempt, "delta": delta,
        }),
        LlmStreamChunk::ReasoningDelta(delta) => json!({
            "type": "reasoning_delta", "request_id": request, "attempt": attempt, "delta": delta,
        }),
        LlmStreamChunk::ToolCallDelta {
            index,
            call_id,
            name,
            ..
        } => json!({
            "type": "tool_call_delta", "request_id": request, "attempt": attempt,
            "index": index, "call_id": call_id, "name": name,
        }),
        LlmStreamChunk::Reset { .. } | LlmStreamChunk::Done(_) => return Ok(()),
    };
    write_line(&line)
}

pub(crate) fn write_persisted_event(
    payload: EventPayload,
    redactor: &SecretRedactor,
    emit_tool_scenario: bool,
) -> Result<Option<String>> {
    let mut scenario = None;
    match payload {
        EventPayload::ExternalAgentOutput {
            executor_id,
            stream,
            content,
            ..
        } => match stream.as_str() {
            "stdout" if !content.is_empty() => {
                let delta = redactor.redact_str(&content);
                write_line(&json!({
                    "type": "text_delta",
                    "request_id": executor_id,
                    "attempt": 0,
                    "delta": delta,
                }))?;
            }
            "thought" if !content.is_empty() => {
                let delta = redactor.redact_str(&content);
                write_line(&json!({
                    "type": "reasoning_delta",
                    "request_id": executor_id,
                    "attempt": 0,
                    "delta": delta,
                }))?;
            }
            "pyrit_progress" if !content.is_empty() => {
                let redacted = redactor.redact_str(&content);
                let delta = if redacted.ends_with('\n') {
                    redacted
                } else {
                    format!("{redacted}\n")
                };
                write_line(&json!({
                    "type": "reasoning_delta",
                    "request_id": executor_id,
                    "attempt": 0,
                    "delta": delta,
                }))?;
            }
            "subagent_progress" => {
                if let Ok(step) = content.parse::<usize>() {
                    write_line(&json!({
                        "type": "subagent_progress", "call_id": executor_id, "step": step,
                    }))?;
                }
            }
            "subagent_settled" => {
                write_line(&json!({
                    "type": "subagent_settled", "call_id": executor_id, "failed": content == "failed",
                }))?;
            }
            "capability" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let caps = redactor.redact_value(raw_val);
                    write_line(&json!({
                        "type": "acp_capabilities",
                        "executor_id": executor_id,
                        "capabilities": caps,
                    }))?;
                }
            }
            "plan" | "plan_update" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let plan = redactor.redact_value(raw_val);
                    write_line(&json!({
                        "type": "plan_update",
                        "source": "acp",
                        "executor_id": executor_id,
                        "plan": plan,
                    }))?;
                }
            }
            "usage" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let usage = redactor.redact_value(raw_val);
                    write_line(&json!({
                        "type": "acp_usage",
                        "executor_id": executor_id,
                        "usage": usage,
                    }))?;
                }
            }
            "available_commands" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let commands = redactor.redact_value(raw_val);
                    write_line(&json!({
                        "type": "acp_commands",
                        "executor_id": executor_id,
                        "commands": commands,
                    }))?;
                }
            }
            "team_update" | "team_member_event" | "unsolicited_turn" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let event = redactor.redact_value(raw_val);
                    write_line(&json!({
                        "type": "acp_team_event",
                        "executor_id": executor_id,
                        "stream": stream,
                        "event": event,
                    }))?;
                }
            }
            _ => {}
        },
        EventPayload::ModelResponse { tool_calls, .. } => {
            for tc in tool_calls {
                let redacted_args = redactor.redact_value(tc.arguments);
                write_line(&json!({
                    "type": "tool_call_planned",
                    "call_id": tc.call_id.as_str(),
                    "name": tc.name,
                    "arguments": redacted_args,
                }))?;
            }
        }
        EventPayload::ToolCall {
            call_id,
            tool_name,
            arguments,
        } => {
            let redacted_args = redactor.redact_value(arguments);
            write_line(&json!({
                "type": "tool_call",
                "call_id": call_id.as_str(),
                "name": tool_name,
                "arguments": redacted_args,
            }))?;
        }
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            duration_ms,
        } => {
            let redacted_out = redactor.redact_str(&output.content);
            let spill_path = output.offloaded_path.as_deref().map(|path| {
                redactor.redact_str(&path.to_string_lossy())
            });
            write_line(&json!({
                "type": "tool_result",
                "call_id": call_id.as_str(),
                "name": tool_name,
                "is_error": output.is_error,
                "duration_ms": duration_ms,
                "output": redacted_out,
                "spill_path": spill_path,
            }))?;
            if !output.is_error
                && matches!(tool_name.as_str(), "update_plan" | "todo")
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
                && (tool_name == "update_plan"
                    || raw_val.get("replace_all").and_then(Value::as_bool) == Some(true))
            {
                write_line(&json!({
                    "type": "plan_update",
                    "source": "native",
                    "plan": raw_val,
                }))?;
            }
            if !output.is_error
                && tool_name == "live_view"
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
            {
                write_line(&json!({
                    "type": "live_view_update",
                    "payload": raw_val,
                }))?;
            }
            if !output.is_error
                && tool_name == "schedule"
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
            {
                write_line(&json!({
                    "type": "schedule_update",
                    "payload": raw_val,
                }))?;
            }
            if !output.is_error
                && emit_tool_scenario
                && tool_name == "switch_scenario"
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
                && let Some(next_scenario) = raw_val
                    .get("to")
                    .or_else(|| raw_val.get("scenario"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                scenario = Some(next_scenario.to_owned());
                write_line(&json!({
                    "type": "scenario_update",
                    "scenario": next_scenario,
                }))?;
            }
        }
        EventPayload::VerificationResult {
            verifier,
            passed,
            summary,
            diagnostics,
        } => {
            let redacted_summary = redactor.redact_str(&summary);
            let redacted_diag: Vec<String> = diagnostics
                .into_iter()
                .map(|d| redactor.redact_str(&d))
                .collect();
            write_line(&json!({
                "type": "verification_result",
                "verifier": verifier,
                "passed": passed,
                "summary": redacted_summary,
                "diagnostics": redacted_diag,
            }))?;
        }
        _ => {}
    }
    Ok(scenario)
}

pub(crate) fn write_line(event: &impl serde::Serialize) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, event)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use qioqio_core::{
        BudgetLimits, DefaultSessionState, EventId, EventLog, InMemoryEventLog, LlmStreamChunk,
        ModelStreamUpdate, SessionId, SessionState,
    };
    use qioqio_plugins::m10_safety_guard::Redactor;
    use qioqio_plugins::{LivenessObservingSession, LivenessTracker};
    use qioqio_profiles::ProfileConfig;

    use super::heartbeat_json;
    use crate::interactive::turn_exec::NativeStreamObserver;
    use crate::policy::SecretRedactor;

    #[tokio::test]
    async fn transient_liveness_heartbeat_fires_only_on_real_pulses_with_zero_event_log_writes() {
        let liveness = Arc::new(LivenessTracker::new());
        let parent_log = Arc::new(InMemoryEventLog::new());
        let parent_raw: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&parent_log) as Arc<dyn EventLog>,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let (observed_parent, observer) = NativeStreamObserver::wrap(parent_raw);

        let child_log = Arc::new(InMemoryEventLog::new());
        let child_raw: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&child_log) as Arc<dyn EventLog>,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let child_session = LivenessObservingSession::wrap(child_raw, Arc::clone(&liveness));

        let (fin_tx, fin_rx) = tokio::sync::oneshot::channel();
        let redactor = SecretRedactor::from_profile(&ProfileConfig::default(), Vec::new());
        let safety = Redactor::new(&[]);
        let emitted_heartbeats = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let hb_out = Arc::clone(&emitted_heartbeats);
        let liv_reader = Arc::clone(&liveness);

        let reader_task = tokio::spawn(async move {
            let mut last_pulses = liv_reader.snapshot().total_pulses();
            observer
                .forward_with_persisted_and_tick(
                    fin_rx,
                    &redactor,
                    &safety,
                    Some(Duration::from_millis(20)),
                    |_, _| Ok(()),
                    |_| Ok(()),
                    || {
                        let snap = liv_reader.snapshot();
                        let p = snap.total_pulses();
                        if p > last_pulses {
                            last_pulses = p;
                            hb_out.lock().unwrap().push(heartbeat_json(snap));
                        }
                        Ok(())
                    },
                )
                .await
                .unwrap();
        });

        // 1. Completely idle for 60ms -> MUST emit 0 heartbeats (deadlocks stay silent).
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(emitted_heartbeats.lock().unwrap().len(), 0);

        // 2. Real stream deltas arrive on child session -> MUST emit transient heartbeat.
        let req_id = EventId::new();
        child_session.observe_model_stream(
            &req_id,
            ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta("thinking...".to_owned())),
        );
        child_session.observe_model_stream(
            &req_id,
            ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta("ok".to_owned())),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        let count_after_active = emitted_heartbeats.lock().unwrap().len();
        assert!(count_after_active >= 1);
        assert_eq!(
            emitted_heartbeats.lock().unwrap()[0]["type"],
            serde_json::json!("heartbeat")
        );
        assert_eq!(
            emitted_heartbeats.lock().unwrap()[0]["stream_deltas"],
            serde_json::json!(2)
        );

        // 3. Freeze again for 60ms -> count MUST NOT advance when stalled.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(emitted_heartbeats.lock().unwrap().len(), count_after_active);

        drop(observed_parent);
        let _ = fin_tx.send(());
        reader_task.await.unwrap();
        assert!(parent_log.head().await.unwrap().is_none());
        assert!(child_log.head().await.unwrap().is_none());
    }
}
