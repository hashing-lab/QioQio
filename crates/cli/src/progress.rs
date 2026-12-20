use std::sync::{Arc, Mutex};

use qioqio_core::{EventEnvelope, EventPayload, ExecutorKind, RunTermination, TokenUsage};
use qioqio_evals::EvalTrialOutcome;

type ProgressSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct ProgressState {
    step: usize,
    usage: TokenUsage,
}

/// Emits concise single-line progress updates strictly to `stderr` (or an injected test sink).
/// Never logs raw tool arguments, environment variables, or file contents.
pub struct ProgressReporter {
    enabled: bool,
    max_steps: usize,
    state: Mutex<ProgressState>,
    sink: ProgressSink,
}

impl ProgressReporter {
    pub fn new_stderr(enabled: bool, max_steps: usize) -> Self {
        Self::with_sink(
            enabled,
            max_steps,
            Arc::new(|line| {
                eprintln!("{line}");
            }),
        )
    }

    pub fn with_sink(enabled: bool, max_steps: usize, sink: ProgressSink) -> Self {
        Self {
            enabled,
            max_steps,
            state: Mutex::new(ProgressState::default()),
            sink,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn emit(&self, line: String) {
        if self.enabled {
            (self.sink)(&line);
        }
    }

    pub fn emit_stage(&self, role: &str, executor: &ExecutorKind, model: Option<&str>) {
        if !self.enabled {
            return;
        }
        let desc = match executor {
            ExecutorKind::Native => {
                let m = model
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default");
                format!("native model={m}")
            }
            ExecutorKind::Acp { adapter } => format!("acp({adapter})"),
            ExecutorKind::GenericCli { command } => format!("generic_cli({command})"),
        };
        self.emit(format!("[qioqio] stage={role} executor={desc}"));
    }

    pub fn on_event(&self, event: &EventEnvelope) {
        if !self.enabled {
            return;
        }
        match &event.payload {
            EventPayload::ModelResponse {
                tool_calls, usage, ..
            } => {
                let (step, snapshot) = if let Ok(mut guard) = self.state.lock() {
                    guard.step = guard.step.saturating_add(1);
                    guard.usage.accumulate(usage);
                    (guard.step, guard.usage)
                } else {
                    return;
                };
                if tool_calls.is_empty() {
                    self.emit(format!(
                        "[qioqio] step={} turn=response | tokens: {}",
                        self.format_step(step),
                        format_usage(&snapshot)
                    ));
                }
            }
            EventPayload::ToolResult {
                tool_name,
                output,
                duration_ms,
                ..
            } => {
                let (step, snapshot) = if let Ok(mut guard) = self.state.lock() {
                    if matches!(
                        event.executor_kind,
                        ExecutorKind::Acp { .. } | ExecutorKind::GenericCli { .. }
                    ) {
                        guard.step = guard.step.saturating_add(1);
                    }
                    (guard.step, guard.usage)
                } else {
                    return;
                };
                let status = if !output.is_error { "ok" } else { "err" };
                self.emit(format!(
                    "[qioqio] step={} tool={} {} ({}ms) | tokens: {}",
                    self.format_step(step),
                    tool_name,
                    status,
                    duration_ms,
                    format_usage(&snapshot)
                ));
            }
            EventPayload::ExternalAgentOutput {
                stream, content, ..
            } if stream == "usage" => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(content)
                    && let Ok(mut guard) = self.state.lock()
                {
                    let inp = val.get("input_tokens").and_then(serde_json::Value::as_u64);
                    let out = val.get("output_tokens").and_then(serde_json::Value::as_u64);
                    let cached = val.get("cached_tokens").and_then(serde_json::Value::as_u64);
                    let reason = val.get("reasoning_tokens").and_then(serde_json::Value::as_u64);
                    if inp.is_some() || out.is_some() || cached.is_some() || reason.is_some() {
                        if let Some(v) = inp {
                            guard.usage.input_tokens = guard.usage.input_tokens.max(v);
                        }
                        if let Some(v) = out {
                            guard.usage.output_tokens = guard.usage.output_tokens.max(v);
                        }
                        if let Some(v) = cached {
                            guard.usage.cached_tokens = guard.usage.cached_tokens.max(v);
                        }
                        if let Some(v) = reason {
                            guard.usage.reasoning_tokens = guard.usage.reasoning_tokens.max(v);
                        }
                    } else if let Some(used) = val.get("used").and_then(serde_json::Value::as_u64) {
                        guard.usage.input_tokens = guard.usage.input_tokens.max(used);
                    }
                }
            }
            EventPayload::VerificationResult {
                verifier, passed, ..
            } => {
                let status = if *passed { "passed" } else { "failed" };
                self.emit(format!("[qioqio] verify={verifier} {status}"));
            }
            _ => {}
        }
    }

    pub fn emit_finish(&self, verified: bool, termination: &RunTermination) {
        if !self.enabled {
            return;
        }
        let status = if verified { "passed" } else { "failed" };
        let term = termination_label(termination);
        self.emit(format!("[qioqio] verify={status} | termination={term}"));
    }

    pub fn emit_finish_with_usage(
        &self,
        verified: bool,
        termination: &RunTermination,
        usage: &TokenUsage,
    ) {
        if !self.enabled {
            return;
        }
        let status = if verified { "passed" } else { "failed" };
        let term = termination_label(termination);
        if usage.total_tokens() > 0 {
            self.emit(format!(
                "[qioqio] verify={status} | termination={term} | tokens: {}",
                format_usage(usage)
            ));
        } else {
            self.emit(format!("[qioqio] verify={status} | termination={term}"));
        }
    }

    pub fn emit_eval_trial(
        &self,
        task_id: &str,
        repeat_index: usize,
        disable_scaffolds: bool,
        outcome: &EvalTrialOutcome,
    ) {
        if !self.enabled {
            return;
        }
        let scaffolds = if disable_scaffolds { "off" } else { "on" };
        let ok = outcome.error.is_none() && outcome.verified;
        self.emit(format!(
            "[qioqio] eval task={task_id} repeat={repeat_index} scaffolds={scaffolds} ok={ok} ({}ms) | tokens={}",
            outcome.latency_ms,
            format_tokens(outcome.total_tokens)
        ));
    }

    pub fn emit_eval_summary(
        &self,
        suite_name: &str,
        pass_at_1: f64,
        pass_k: f64,
        total_tokens: u64,
    ) {
        if !self.enabled {
            return;
        }
        self.emit(format!(
            "[qioqio] eval suite={suite_name} pass@1={pass_at_1:.2} pass^k={pass_k:.2} | tokens={}",
            format_tokens(total_tokens)
        ));
    }

    fn format_step(&self, step: usize) -> String {
        if self.max_steps > 0 {
            format!("{step}/{}", self.max_steps)
        } else {
            step.to_string()
        }
    }
}

fn termination_label(termination: &RunTermination) -> &'static str {
    match termination {
        RunTermination::Completed => "completed",
        RunTermination::BudgetExceeded { .. } => "budget_exceeded",
        RunTermination::MaxStopRetriesExceeded { .. } => "max_stop_retries_exceeded",
        RunTermination::Blocked { .. } => "blocked",
        RunTermination::Cancelled => "cancelled",
    }
}

fn format_usage(usage: &TokenUsage) -> String {
    format!(
        "{} in ({} cached) / {} out",
        format_tokens(usage.input_tokens),
        format_tokens(usage.cached_tokens),
        format_tokens(usage.output_tokens),
    )
}

fn format_tokens(count: u64) -> String {
    if count >= 1000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use qioqio_core::{AgentId, FinishReason, ToolCallId, ToolCallSpec, ToolOutput};

    #[test]
    fn progress_reporter_formats_events_and_never_leaks_arguments() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = Arc::clone(&lines);
        let reporter = ProgressReporter::with_sink(
            true,
            64,
            Arc::new(move |line| {
                captured.lock().unwrap().push(line.to_owned());
            }),
        );

        reporter.emit_stage("worker", &ExecutorKind::Native, Some("openrouter/free"));

        let resp_ev = EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "openrouter/free".to_owned(),
                content: "SECRET_RESPONSE_BODY".to_owned(),
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "edit",
                    json!({"path": "secret.txt", "edits": [{"old_text": "a", "new_text": "SECRET_ARG_VALUE"}]}),
                )],
                usage: TokenUsage {
                    input_tokens: 12_400,
                    cached_tokens: 7_900,
                    output_tokens: 800,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::ToolCalls,
                reasoning_content: None,
                opaque_state: None,
            },
        );
        reporter.on_event(&resp_ev);

        let tool_ev = EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "edit".to_owned(),
                output: ToolOutput::ok("SECRET_TOOL_OUTPUT"),
                duration_ms: 118,
            },
        );
        reporter.on_event(&tool_ev);

        let verify_ev = EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::VerificationResult {
                verifier: "m07_deterministic_verifier".to_owned(),
                passed: true,
                summary: "ok".to_owned(),
                diagnostics: Vec::new(),
            },
        );
        reporter.on_event(&verify_ev);
        reporter.emit_finish(true, &RunTermination::Completed);

        let out = lines.lock().unwrap().join("\n");
        assert!(out.contains("[qioqio] stage=worker executor=native model=openrouter/free"));
        assert!(out.contains(
            "[qioqio] step=1/64 tool=edit ok (118ms) | tokens: 12.4k in (7.9k cached) / 800 out"
        ));
        assert!(out.contains("[qioqio] verify=m07_deterministic_verifier passed"));
        assert!(out.contains("[qioqio] verify=passed | termination=completed"));
        assert!(!out.contains("SECRET_ARG_VALUE"));
        assert!(!out.contains("SECRET_RESPONSE_BODY"));
        assert!(!out.contains("SECRET_TOOL_OUTPUT"));
    }
}
