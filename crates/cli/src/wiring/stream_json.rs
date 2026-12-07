use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{AgentRunOutcome, EventPayload, LlmStreamChunk, ModelStreamUpdate, SessionState};
use qioqio_plugins::m10_safety_guard::{Redactor, redaction::is_sensitive_env_key};
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::exec_run::exec_run_inner;
use crate::commands::RunArgs;
use crate::interactive::turn_exec::NativeStreamObserver;
use crate::policy::SecretRedactor;

pub async fn exec_run_stream_json(args: RunArgs) -> Result<AgentRunOutcome> {
    exec_run_stream_json_with_resume(args, None).await
}

pub async fn exec_run_stream_json_with_resume(
    args: RunArgs,
    resume_log: Option<std::path::PathBuf>,
) -> Result<AgentRunOutcome> {
    let (started_tx, started_rx) = oneshot::channel();
    let (finished_tx, finished_rx) = oneshot::channel();
    let run = async {
        let outcome = exec_run_inner(args, resume_log, Some(started_tx)).await;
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
    if let Some((redactor, safety_redactor)) = output? {
        let result = redactor.redact_value(serde_json::to_value(&outcome)?);
        let result = safety_redactor.redact_value(result).await;
        write_line(&json!({ "type": "final_result", "result": result }))?;
    }
    Ok(outcome)
}

pub(super) struct StreamJson {
    observer: NativeStreamObserver,
    redactor: SecretRedactor,
    safety_redactor: Redactor,
}

impl StreamJson {
    pub(super) fn observe(
        session: Arc<dyn SessionState>,
        workspace_secrets: Vec<String>,
        credential_secrets: &[String],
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
            },
        )
    }

    async fn write_deltas(
        self,
        finished: oneshot::Receiver<()>,
    ) -> Result<(SecretRedactor, Redactor)> {
        let Self {
            observer,
            redactor,
            safety_redactor,
        } = self;

        let mut attempts = HashMap::new();
        observer
            .forward_with_persisted(
                finished,
                &redactor,
                &safety_redactor,
                |request_id, update| {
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
                        LlmStreamChunk::ToolCallDelta { index, call_id, name, .. } => json!({
                            "type": "tool_call_delta", "request_id": request, "attempt": attempt,
                            "index": index, "call_id": call_id, "name": name,
                        }),
                        LlmStreamChunk::Done(_) => return Ok(()),
                    };
                    write_line(&line)
                },
                |env| {
                    if let EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream,
                        content,
                        ..
                    } = env.payload
                    {
                        match stream.as_str() {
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
                            _ => {}
                        }
                    }
                    Ok(())
                },
            )
            .await?;
        Ok((redactor, safety_redactor))
    }
}

fn write_line(event: &Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, event)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}
