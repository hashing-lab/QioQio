//! Append-only, secret-redacted LLM call trace recorder (`<session_dir>/llm_trace.jsonl`).
//!
//! Wraps any `LlmProvider` at the CLI/Harness wiring boundary so every model call captures the
//! exact post-plugin `LlmRequest` (static system prefix, messages, tools, parameters) and
//! `LlmResponse` (content, reasoning, tool calls, usage, TTFT, duration, or error) without
//! polluting the frozen `qioqio-core` `events.jsonl` event log.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use qioqio_core::{
    CacheHint, ChatMessage, CoreResult, EventId, FinishReason, LlmProvider, LlmRequest,
    LlmResponse, LlmStream, LlmStreamChunk, ReasoningEffort, TokenUsage, ToolCallSpec, ToolSpec,
};
use qioqio_plugins::LivenessTracker;
use qioqio_plugins::m10_safety_guard::redaction::is_sensitive_env_key;
use qioqio_profiles::ProfileConfig;
use serde::{Deserialize, Serialize};

use super::SecretRedactor;

pub const LLM_TRACE_FILE_NAME: &str = "llm_trace.jsonl";
pub const REASONING_SALVAGE_FILE_NAME: &str = "reasoning_salvages.jsonl";
pub const LLM_TRACE_SCHEMA_VERSION: u32 = 1;
const MAX_TRACE_TEXT_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmTraceRequest {
    pub model: String,
    pub prefix_hash: String,
    pub static_system_prefix: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub visible_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hint: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl LlmTraceRequest {
    pub fn from_request(req: &LlmRequest) -> Self {
        let visible_tools = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.clone())
            .collect();
        let messages = req
            .messages
            .iter()
            .map(|m| {
                let mut cloned = m.clone();
                cloned.content = cap_trace_text(&cloned.content);
                if let Some(ref r) = cloned.reasoning_content {
                    cloned.reasoning_content = Some(cap_trace_text(r));
                }
                cloned
            })
            .collect();
        Self {
            model: req.model.clone(),
            prefix_hash: req.prefix_hash(),
            static_system_prefix: cap_trace_text(&req.static_system_prefix),
            messages,
            tools: req.tools.clone(),
            visible_tools,
            reasoning_effort: req.reasoning_effort,
            cache_hint: req.cache_hint.clone(),
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            timeout_ms: req.timeout_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmTraceResponse {
    pub model: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallSpec>,
    pub usage: TokenUsage,
    pub finish_reason: FinishReason,
}

impl LlmTraceResponse {
    pub fn from_response(resp: &LlmResponse) -> Self {
        Self {
            model: resp.model.clone(),
            content: cap_trace_text(&resp.content),
            reasoning_content: resp.reasoning_content.as_deref().map(cap_trace_text),
            tool_calls: resp.tool_calls.clone(),
            usage: resp.usage,
            finish_reason: resp.finish_reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmTraceRecord {
    pub schema_version: u32,
    pub seq: u64,
    pub call_id: String,
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    pub role: String,
    pub provider_id: String,
    pub stream: bool,
    pub request: LlmTraceRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<LlmTraceResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Thread-safe append-only JSONL sink for `<session_dir>/llm_trace.jsonl`.
pub struct LlmTraceSink {
    path: PathBuf,
    redactor: SecretRedactor,
    next_seq: AtomicU64,
    write_lock: Mutex<()>,
    liveness: Arc<LivenessTracker>,
}

impl LlmTraceSink {
    /// Creates a trace sink writing to `<session_dir>/llm_trace.jsonl` with always-on redaction.
    pub fn for_session_dir(
        session_dir: &Path,
        source_redactor: Option<&SecretRedactor>,
    ) -> Arc<Self> {
        Self::for_session_dir_with_liveness(
            session_dir,
            source_redactor,
            Arc::new(LivenessTracker::new()),
        )
    }

    /// Creates a trace sink wired to a shared transient [`LivenessTracker`] so every real
    /// streaming LLM chunk across all roles advances liveness without polluting `events.jsonl`.
    pub fn for_session_dir_with_liveness(
        session_dir: &Path,
        source_redactor: Option<&SecretRedactor>,
        liveness: Arc<LivenessTracker>,
    ) -> Arc<Self> {
        let path = session_dir.join(LLM_TRACE_FILE_NAME);
        let seed_literals = source_redactor
            .map(SecretRedactor::snapshot_literals)
            .unwrap_or_default();
        // Always redact secrets in trace files even if M10 output redaction is toggled off.
        let redactor = SecretRedactor::from_profile(&ProfileConfig::default(), seed_literals);
        redactor.add_literals(
            std::env::vars()
                .filter_map(|(key, value)| is_sensitive_env_key(&key).then_some(value)),
        );
        let existing_count = count_existing_lines(&path);
        Arc::new(Self {
            path,
            redactor,
            next_seq: AtomicU64::new(existing_count.saturating_add(1)),
            write_lock: Mutex::new(()),
            liveness,
        })
    }

    pub fn liveness(&self) -> &Arc<LivenessTracker> {
        &self.liveness
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn reasoning_salvage_path(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(REASONING_SALVAGE_FILE_NAME)
    }

    /// Returns a [`qioqio_llm::SalvageEventSink`] bound to this trace sink so aborted
    /// `PureReasoning` streams are persisted (redacted) to `<session_dir>/reasoning_salvages.jsonl`.
    pub fn salvage_sink(self: &Arc<Self>, role: impl Into<String>) -> qioqio_llm::SalvageEventSink {
        let sink = Arc::clone(self);
        let role = role.into();
        Arc::new(move |event| {
            sink.record_reasoning_salvage(&role, &event);
        })
    }

    /// Fail-open redacted append of one aborted-reasoning salvage event to
    /// `<session_dir>/reasoning_salvages.jsonl`.
    pub fn record_reasoning_salvage(&self, role: &str, event: &qioqio_llm::ReasoningSalvageEvent) {
        let payload = serde_json::json!({
            "schema_version": LLM_TRACE_SCHEMA_VERSION,
            "recorded_at": now_utc_rfc3339(),
            "role": role,
            "model": event.model,
            "tier": event.tier,
            "trigger": event.trigger,
            "spin_signal": event.spin_signal,
            "spin_score": event.spin_score,
            "supervisor_pathology": event.supervisor_pathology,
            "reasoning_chars": event.reasoning_chars,
            "reasoning_secs": event.reasoning_secs,
            "captured_truncated": event.captured_truncated,
            "aborted_reasoning": cap_trace_text(&event.aborted_reasoning),
            "salvage_excerpt": cap_trace_text(&event.salvage_excerpt),
        });
        let redacted = self.redactor.redact_value(payload);
        let Ok(mut line) = serde_json::to_string(&redacted) else {
            return;
        };
        line.push('\n');

        let salvage_path = self.reasoning_salvage_path();
        let Ok(_guard) = self.write_lock.lock() else {
            return;
        };
        if let Some(parent) = salvage_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            tracing::warn!(path = %salvage_path.display(), error = %err, "failed creating reasoning salvage dir");
            return;
        }
        match OpenOptions::new().create(true).append(true).open(&salvage_path) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(line.as_bytes()) {
                    tracing::warn!(path = %salvage_path.display(), error = %err, "failed writing reasoning salvage record");
                }
            }
            Err(err) => {
                tracing::warn!(path = %salvage_path.display(), error = %err, "failed opening reasoning salvage file");
            }
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Fail-open redacted append of one trace record as a single NDJSON line.
    pub fn record(&self, record: LlmTraceRecord) {
        let Ok(raw_val) = serde_json::to_value(&record) else {
            return;
        };
        let redacted = self.redactor.redact_value(raw_val);
        let Ok(mut line) = serde_json::to_string(&redacted) else {
            return;
        };
        line.push('\n');

        let Ok(_guard) = self.write_lock.lock() else {
            return;
        };
        if let Some(parent) = self.path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            tracing::warn!(path = %self.path.display(), error = %err, "failed creating llm trace dir");
            return;
        }
        match OpenOptions::new().create(true).append(true).open(&self.path) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(line.as_bytes()) {
                    tracing::warn!(path = %self.path.display(), error = %err, "failed appending llm trace record");
                }
            }
            Err(err) => {
                tracing::warn!(path = %self.path.display(), error = %err, "failed opening llm trace file");
            }
        }
    }
}

/// Decorator around any `LlmProvider` that records full request/response pairs into `LlmTraceSink`.
pub struct TracingLlmProvider {
    inner: Arc<dyn LlmProvider>,
    role: String,
    sink: Arc<LlmTraceSink>,
}

impl TracingLlmProvider {
    pub fn wrap(
        inner: Arc<dyn LlmProvider>,
        role: impl Into<String>,
        sink: Arc<LlmTraceSink>,
    ) -> Arc<dyn LlmProvider> {
        Arc::new(Self {
            inner,
            role: role.into(),
            sink,
        })
    }

    pub fn wrap_optional(
        inner: Arc<dyn LlmProvider>,
        role: impl Into<String>,
        sink: Option<&Arc<LlmTraceSink>>,
    ) -> Arc<dyn LlmProvider> {
        match sink {
            Some(s) => Self::wrap(inner, role, Arc::clone(s)),
            None => inner,
        }
    }
}

#[async_trait]
impl LlmProvider for TracingLlmProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let seq = self.sink.next_seq();
        let call_id = EventId::new().as_str().to_owned();
        let started_at = now_utc_rfc3339();
        let start = Instant::now();
        let trace_req = LlmTraceRequest::from_request(&request);
        let provider_id = self.inner.provider_id().to_owned();

        let result = self.inner.complete(request).await;
        let finished_at = now_utc_rfc3339();
        let duration_ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        let (response, error) = match &result {
            Ok(resp) => (Some(LlmTraceResponse::from_response(resp)), None),
            Err(err) => (None, Some(err.to_string())),
        };
        self.sink.record(LlmTraceRecord {
            schema_version: LLM_TRACE_SCHEMA_VERSION,
            seq,
            call_id,
            started_at,
            finished_at,
            duration_ms,
            ttft_ms: None,
            role: self.role.clone(),
            provider_id,
            stream: false,
            request: trace_req,
            response,
            error,
        });
        result
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let seq = self.sink.next_seq();
        let call_id = EventId::new().as_str().to_owned();
        let started_at = now_utc_rfc3339();
        let start = Instant::now();
        let trace_req = LlmTraceRequest::from_request(&request);
        let provider_id = self.inner.provider_id().to_owned();

        let mut upstream = match self.inner.stream(request).await {
            Ok(s) => s,
            Err(err) => {
                self.sink.record(LlmTraceRecord {
                    schema_version: LLM_TRACE_SCHEMA_VERSION,
                    seq,
                    call_id,
                    started_at,
                    finished_at: now_utc_rfc3339(),
                    duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    ttft_ms: None,
                    role: self.role.clone(),
                    provider_id,
                    stream: true,
                    request: trace_req,
                    response: None,
                    error: Some(err.to_string()),
                });
                return Err(err);
            }
        };

        let (tx, rx) = tokio::sync::mpsc::channel(32);
        let sink = Arc::clone(&self.sink);
        let role = self.role.clone();
        tokio::spawn(async move {
            let _in_flight_guard = sink.liveness().enter_llm_stream();
            let mut ttft_ms: Option<u64> = None;
            let mut final_response: Option<LlmTraceResponse> = None;
            let mut final_error: Option<String> = None;

            while let Some(item) = upstream.recv().await {
                match &item {
                    Ok(
                        LlmStreamChunk::TextDelta(_)
                        | LlmStreamChunk::ReasoningDelta(_)
                        | LlmStreamChunk::ToolCallDelta { .. },
                    ) => {
                        sink.liveness().record_llm_delta();
                        if ttft_ms.is_none() {
                            ttft_ms =
                                Some(start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                        }
                    }
                    Ok(LlmStreamChunk::Reset { .. }) => {
                        sink.liveness().record_llm_delta();
                    }
                    Ok(LlmStreamChunk::Done(resp)) => {
                        final_response = Some(LlmTraceResponse::from_response(resp));
                    }
                    Err(err) => {
                        final_error = Some(err.to_string());
                    }
                }
                if tx.send(item).await.is_err() {
                    if final_response.is_none() && final_error.is_none() {
                        final_error = Some("stream cancelled by consumer".to_owned());
                    }
                    break;
                }
            }

            if final_response.is_none() && final_error.is_none() {
                final_error = Some("model stream closed before Done".to_owned());
            }

            sink.record(LlmTraceRecord {
                schema_version: LLM_TRACE_SCHEMA_VERSION,
                seq,
                call_id,
                started_at,
                finished_at: now_utc_rfc3339(),
                duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                ttft_ms,
                role,
                provider_id,
                stream: true,
                request: trace_req,
                response: final_response,
                error: final_error,
            });
        });

        Ok(rx)
    }
}

fn now_utc_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    // Howard Hinnant's civil-from-days algorithm (UTC Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn count_existing_lines(path: &Path) -> u64 {
    let Ok(raw) = fs::read_to_string(path) else {
        return 0;
    };
    raw.lines().filter(|l| !l.trim().is_empty()).count() as u64
}

fn cap_trace_text(raw: &str) -> String {
    if raw.len() <= MAX_TRACE_TEXT_BYTES {
        return raw.to_owned();
    }
    let mut end = MAX_TRACE_TEXT_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = raw.len().saturating_sub(end);
    format!("{}\n… [truncated {omitted} bytes]", &raw[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::CoreError;

    struct StubLlm {
        resp: Option<LlmResponse>,
        err: Option<String>,
    }

    #[async_trait]
    impl LlmProvider for StubLlm {
        fn provider_id(&self) -> &str {
            "stub-provider"
        }

        async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
            if let Some(ref e) = self.err {
                return Err(CoreError::Model(e.clone()));
            }
            Ok(self.resp.clone().expect("stub resp"))
        }
    }

    fn sample_req() -> LlmRequest {
        LlmRequest {
            model: "claude-sonnet-4".to_owned(),
            static_system_prefix: "System secret sk-ant-1234567890abcdefghij".to_owned(),
            messages: vec![ChatMessage::user("hello with my-explicit-secret-token")],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: Some(ReasoningEffort::Medium),
            cache_hint: None,
            temperature: Some(0.2),
            max_tokens: Some(1024),
            timeout_ms: None,
        }
    }

    fn sample_resp() -> LlmResponse {
        LlmResponse {
            model: "claude-sonnet-4".to_owned(),
            content: "reply ok".to_owned(),
            reasoning_content: Some("thinking step".to_owned()),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 120,
                output_tokens: 45,
                cached_tokens: 80,
                cache_creation_tokens: 0,
                reasoning_tokens: 15,
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        }
    }

    #[tokio::test]
    async fn tracing_provider_records_stream_complete_error_and_redacts_secrets() {
        let dir_path = std::env::temp_dir().join(format!(
            "qioqio-llm-trace-test-{}",
            EventId::new().as_str()
        ));
        fs::create_dir_all(&dir_path).expect("mkdir test dir");
        let src_redactor = SecretRedactor::from_profile(
            &ProfileConfig::default(),
            vec!["my-explicit-secret-token".to_owned()],
        );
        let sink = LlmTraceSink::for_session_dir(&dir_path, Some(&src_redactor));

        let ok_llm = TracingLlmProvider::wrap(
            Arc::new(StubLlm {
                resp: Some(sample_resp()),
                err: None,
            }),
            "worker",
            Arc::clone(&sink),
        );
        let mut rx = ok_llm.stream(sample_req()).await.expect("stream");
        while let Some(chunk) = rx.recv().await {
            let _ = chunk.expect("chunk ok");
        }

        let err_llm = TracingLlmProvider::wrap(
            Arc::new(StubLlm {
                resp: None,
                err: Some("HTTP 429 rate limit".to_owned()),
            }),
            "reviewer",
            Arc::clone(&sink),
        );
        assert!(err_llm.complete(sample_req()).await.is_err());

        // Give the spawned stream forwarder a brief moment to flush its JSONL line.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let raw = fs::read_to_string(dir_path.join(LLM_TRACE_FILE_NAME)).expect("read trace");
        let _ = fs::remove_dir_all(&dir_path);
        assert!(!raw.contains("sk-ant-1234567890abcdefghij"));
        assert!(!raw.contains("my-explicit-secret-token"));
        assert!(raw.contains("[REDACTED]"));

        let records: Vec<LlmTraceRecord> = raw
            .lines()
            .map(|l| serde_json::from_str(l).expect("parse record"))
            .collect();
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|r| r.stream
            && r.role == "worker"
            && r.ttft_ms.is_some()
            && r.response
                .as_ref()
                .is_some_and(|resp| resp.reasoning_content.as_deref() == Some("thinking step")
                    && resp.usage.cached_tokens == 80)));
        assert!(records.iter().any(|r| !r.stream
            && r.role == "reviewer"
            && r.error
                .as_deref()
                .is_some_and(|e| e.contains("HTTP 429"))));
    }
}
