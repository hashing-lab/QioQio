//! Read-only domain model and dual-source loader for session LLM Call Traces.
//!
//! Primary source: `<session_dir>/llm_trace.jsonl` (full post-plugin request/response payloads,
//! TTFT, latency, reasoning content, tools schema, and errors recorded by `TracingLlmProvider`).
//! Secondary / fallback source: `<session_dir>/events.jsonl` (interleaves `ToolCall`/`ToolResult`
//! entries in chronological order, reconstructs summary `ModelRequest`/`ModelResponse` pairs for
//! legacy sessions without `llm_trace.jsonl`, and surfaces ACP external agent output streams).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use qioqio_core::{
    CacheHint, ChatMessage, EventEnvelope, EventPayload, FinishReason, ReasoningEffort, TokenUsage,
    ToolCallSpec, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::{Locale, tr};

pub const LLM_TRACE_FILE_NAME: &str = "llm_trace.jsonl";
pub const EVENTS_LOG_FILE_NAME: &str = "events.jsonl";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TraceSourceKind {
    #[default]
    Empty,
    FullLlmTrace,
    EventsFallback,
    AcpEventsOnly,
}

impl TraceSourceKind {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Empty => tr(locale, "No trace data", "暂无轨迹数据"),
            Self::FullLlmTrace => tr(locale, "llm_trace.jsonl (full)", "llm_trace.jsonl（完整请求/响应）"),
            Self::EventsFallback => tr(locale, "events.jsonl (summary)", "events.jsonl（历史摘要回退）"),
            Self::AcpEventsOnly => tr(locale, "ACP events.jsonl", "ACP 事件流 (events.jsonl)"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallTraceFilter {
    #[default]
    All,
    LlmOnly,
    ToolsOnly,
    ErrorsOnly,
}

impl CallTraceFilter {
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::LlmOnly,
        Self::ToolsOnly,
        Self::ErrorsOnly,
    ];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::All => tr(locale, "All", "全部"),
            Self::LlmOnly => tr(locale, "LLM", "LLM"),
            Self::ToolsOnly => tr(locale, "Tools", "工具"),
            Self::ErrorsOnly => tr(locale, "Errors", "错误"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallTraceDetailTab {
    #[default]
    Request,
    Response,
    Tools,
    RawJson,
}

impl CallTraceDetailTab {
    pub const ALL: [Self; 4] = [Self::Request, Self::Response, Self::Tools, Self::RawJson];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Request => tr(locale, "Request", "请求"),
            Self::Response => tr(locale, "Response", "响应"),
            Self::Tools => tr(locale, "Tools", "工具"),
            Self::RawJson => tr(locale, "Raw JSON", "原始 JSON"),
        }
    }
}

/// Display mode for structured JSON viewers (Code syntax-highlighted view, interactive
/// collapsible Tree, or direct Dialogue rendering for conversation JSON payloads).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JsonViewMode {
    #[default]
    Code,
    Tree,
    Dialogue,
}

impl JsonViewMode {
    pub const ALL: [Self; 2] = [Self::Code, Self::Tree];
    pub const WITH_DIALOGUE: [Self; 3] = [Self::Code, Self::Tree, Self::Dialogue];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Code => tr(locale, "Code", "代码"),
            Self::Tree => tr(locale, "Tree", "树形"),
            Self::Dialogue => tr(locale, "Dialogue", "对话"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceLlmRequest {
    pub model: String,
    #[serde(default)]
    pub prefix_hash: String,
    #[serde(default)]
    pub static_system_prefix: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub visible_tools: Vec<String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub cache_hint: Option<CacheHint>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceLlmResponse {
    pub model: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallSpec>,
    #[serde(default)]
    pub usage: TokenUsage,
    pub finish_reason: FinishReason,
}

#[derive(Clone, Debug, Deserialize)]
struct RawLlmTraceRecord {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    call_id: String,
    started_at: DateTime<Utc>,
    #[serde(default)]
    finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    ttft_ms: Option<u64>,
    #[serde(default)]
    role: String,
    #[serde(default)]
    provider_id: String,
    #[serde(default)]
    stream: bool,
    request: TraceLlmRequest,
    #[serde(default)]
    response: Option<TraceLlmResponse>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LlmCallTraceEntry {
    pub id: String,
    pub seq: u64,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: u64,
    pub ttft_ms: Option<u64>,
    pub role: String,
    pub provider_id: String,
    pub stream: bool,
    pub request: TraceLlmRequest,
    pub response: Option<TraceLlmResponse>,
    pub error: Option<String>,
    /// True when reconstructed from `events.jsonl` metadata rather than full `llm_trace.jsonl`.
    pub is_summary_fallback: bool,
    pub message_count_hint: usize,
    pub raw_json: String,
}

impl LlmCallTraceEntry {
    #[must_use]
    pub fn effective_model(&self) -> &str {
        self.response
            .as_ref()
            .map(|r| r.model.as_str())
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(self.request.model.as_str())
    }

    #[must_use]
    pub fn usage(&self) -> TokenUsage {
        self.response.as_ref().map(|r| r.usage).unwrap_or_default()
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.error.is_some()
    }

    #[must_use]
    pub fn cache_hit_percent(&self) -> Option<u8> {
        let u = self.usage();
        if u.input_tokens > 0 && u.cached_tokens > 0 {
            Some(((u.cached_tokens.saturating_mul(100)) / u.input_tokens).min(100) as u8)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolTraceEntry {
    pub id: String,
    pub call_id: String,
    pub tool_name: String,
    pub timestamp: DateTime<Utc>,
    pub arguments: Value,
    pub output: Option<String>,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExternalTraceEntry {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub kind_badge: String,
    pub title: String,
    pub body: String,
    pub is_error: bool,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallTraceItem {
    LlmCall(Box<LlmCallTraceEntry>),
    ToolExecution(Box<ToolTraceEntry>),
    ExternalEvent(Box<ExternalTraceEntry>),
}

impl CallTraceItem {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::LlmCall(c) => &c.id,
            Self::ToolExecution(t) => &t.id,
            Self::ExternalEvent(e) => &e.id,
        }
    }

    #[must_use]
    pub fn timestamp(&self) -> DateTime<Utc> {
        match self {
            Self::LlmCall(c) => c.started_at,
            Self::ToolExecution(t) => t.timestamp,
            Self::ExternalEvent(e) => e.timestamp,
        }
    }

    #[must_use]
    pub fn is_llm(&self) -> bool {
        matches!(self, Self::LlmCall(_))
    }

    #[must_use]
    pub fn is_tool(&self) -> bool {
        matches!(self, Self::ToolExecution(_))
    }

    #[must_use]
    pub fn is_error(&self) -> bool {
        match self {
            Self::LlmCall(c) => c.has_error(),
            Self::ToolExecution(t) => t.is_error,
            Self::ExternalEvent(e) => e.is_error,
        }
    }

    #[must_use]
    pub fn matches_filter(&self, filter: CallTraceFilter) -> bool {
        match filter {
            CallTraceFilter::All => true,
            CallTraceFilter::LlmOnly => self.is_llm(),
            CallTraceFilter::ToolsOnly => self.is_tool(),
            CallTraceFilter::ErrorsOnly => self.is_error(),
        }
    }

    #[must_use]
    pub fn raw_json(&self) -> &str {
        match self {
            Self::LlmCall(c) => &c.raw_json,
            Self::ToolExecution(t) => &t.raw_json,
            Self::ExternalEvent(e) => &e.raw_json,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionCallTrace {
    pub source_kind: TraceSourceKind,
    pub trace_file_path: PathBuf,
    pub events_file_path: PathBuf,
    pub items: Vec<CallTraceItem>,
    pub llm_call_count: usize,
    pub tool_call_count: usize,
    pub error_count: usize,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cached_tokens: u64,
    pub total_reasoning_tokens: u64,
    pub total_duration_ms: u64,
}

impl SessionCallTrace {
    #[must_use]
    pub fn cache_hit_percent(&self) -> Option<u8> {
        if self.total_input_tokens > 0 && self.total_cached_tokens > 0 {
            Some(
                ((self.total_cached_tokens.saturating_mul(100)) / self.total_input_tokens)
                    .min(100) as u8,
            )
        } else {
            None
        }
    }

    #[must_use]
    pub fn count_for_filter(&self, filter: CallTraceFilter) -> usize {
        self.items.iter().filter(|i| i.matches_filter(filter)).count()
    }

    #[must_use]
    pub fn primary_model(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|i| match i {
            CallTraceItem::LlmCall(c) => {
                let m = c.effective_model().trim();
                (!m.is_empty()).then_some(m)
            }
            _ => None,
        })
    }
}

/// Loads a session's call trace from `<session_dir>/llm_trace.jsonl` (primary) and
/// `<session_dir>/events.jsonl` (tool correlation / legacy fallback / ACP stream).
#[must_use]
pub fn load_session_call_trace(session_dir: &Path, is_acp: bool) -> SessionCallTrace {
    let trace_file_path = session_dir.join(LLM_TRACE_FILE_NAME);
    let raw_events_path = session_dir.join(EVENTS_LOG_FILE_NAME);
    let events_file_path = qioqio_core::canonical_event_log_path(&raw_events_path, false)
        .unwrap_or(raw_events_path);

    let trace_raw = fs::read_to_string(&trace_file_path).unwrap_or_default();
    let events_raw = fs::read_to_string(&events_file_path).unwrap_or_default();
    load_session_call_trace_from_strings(
        &trace_raw,
        &events_raw,
        trace_file_path,
        events_file_path,
        is_acp,
    )
}

/// Parses `llm_trace.jsonl` and `events.jsonl` strings (from local disk or fetched over
/// Remote-SSH) into a unified [`SessionCallTrace`].
#[must_use]
pub fn load_session_call_trace_from_strings(
    trace_raw: &str,
    events_raw: &str,
    trace_file_path: PathBuf,
    events_file_path: PathBuf,
    is_acp: bool,
) -> SessionCallTrace {
    let full_llm_calls = parse_llm_trace_str(trace_raw);
    let event_envelopes = parse_events_str(events_raw);

    let mut items: Vec<(DateTime<Utc>, usize, CallTraceItem)> = Vec::new();
    let mut order = 0usize;

    let source_kind = if !full_llm_calls.is_empty() {
        for call in full_llm_calls {
            let ts = call.started_at;
            items.push((ts, order, CallTraceItem::LlmCall(Box::new(call))));
            order += 1;
        }
        append_tool_and_hook_events(&event_envelopes, &mut items, &mut order, false);
        TraceSourceKind::FullLlmTrace
    } else if !event_envelopes.is_empty() {
        if is_acp {
            append_acp_and_tool_events(&event_envelopes, &mut items, &mut order);
            TraceSourceKind::AcpEventsOnly
        } else {
            let has_model_events = event_envelopes.iter().any(|e| {
                matches!(
                    e.payload,
                    EventPayload::ModelRequest { .. } | EventPayload::ModelResponse { .. }
                )
            });
            if has_model_events {
                append_fallback_llm_calls(&event_envelopes, &mut items, &mut order);
                append_tool_and_hook_events(&event_envelopes, &mut items, &mut order, false);
                TraceSourceKind::EventsFallback
            } else {
                append_acp_and_tool_events(&event_envelopes, &mut items, &mut order);
                TraceSourceKind::AcpEventsOnly
            }
        }
    } else {
        TraceSourceKind::Empty
    };

    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let sorted_items: Vec<CallTraceItem> = items.into_iter().map(|(_, _, item)| item).collect();

    let mut trace = SessionCallTrace {
        source_kind,
        trace_file_path,
        events_file_path,
        items: sorted_items,
        ..SessionCallTrace::default()
    };
    for item in &trace.items {
        if item.is_error() {
            trace.error_count += 1;
        }
        match item {
            CallTraceItem::LlmCall(c) => {
                trace.llm_call_count += 1;
                let u = c.usage();
                trace.total_input_tokens = trace.total_input_tokens.saturating_add(u.input_tokens);
                trace.total_output_tokens =
                    trace.total_output_tokens.saturating_add(u.output_tokens);
                trace.total_cached_tokens =
                    trace.total_cached_tokens.saturating_add(u.cached_tokens);
                trace.total_reasoning_tokens = trace
                    .total_reasoning_tokens
                    .saturating_add(u.reasoning_tokens);
                trace.total_duration_ms = trace.total_duration_ms.saturating_add(c.duration_ms);
            }
            CallTraceItem::ToolExecution(_) => {
                trace.tool_call_count += 1;
            }
            CallTraceItem::ExternalEvent(_) => {}
        }
    }
    trace
}

fn parse_llm_trace_str(raw: &str) -> Vec<LlmCallTraceEntry> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<RawLlmTraceRecord>(trimmed) else {
            continue;
        };
        let seq = if rec.seq > 0 {
            rec.seq
        } else {
            (idx + 1) as u64
        };
        let id = if rec.call_id.trim().is_empty() {
            format!("llm-{seq}")
        } else {
            format!("llm-{}", rec.call_id)
        };
        let msg_count = rec.request.messages.len();
        out.push(LlmCallTraceEntry {
            id,
            seq,
            started_at: rec.started_at,
            finished_at: rec.finished_at,
            duration_ms: rec.duration_ms,
            ttft_ms: rec.ttft_ms,
            role: if rec.role.trim().is_empty() {
                "worker".to_owned()
            } else {
                rec.role
            },
            provider_id: rec.provider_id,
            stream: rec.stream,
            request: rec.request,
            response: rec.response,
            error: rec.error,
            is_summary_fallback: false,
            message_count_hint: msg_count,
            raw_json: trimmed.to_owned(),
        });
    }
    out
}

fn parse_events_str(raw: &str) -> Vec<EventEnvelope> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<EventEnvelope>(trimmed).ok()
            }
        })
        .collect()
}

fn append_tool_and_hook_events(
    envelopes: &[EventEnvelope],
    items: &mut Vec<(DateTime<Utc>, usize, CallTraceItem)>,
    order: &mut usize,
    include_user_inputs: bool,
) {
    let mut pending_tools: HashMap<String, usize> = HashMap::new();
    for env in envelopes {
        match &env.payload {
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                let raw_json = serde_json::to_string(env).unwrap_or_default();
                let entry = ToolTraceEntry {
                    id: format!("tool-{}", env.id.as_str()),
                    call_id: call_id.as_str().to_owned(),
                    tool_name: tool_name.clone(),
                    timestamp: env.timestamp,
                    arguments: arguments.clone(),
                    output: None,
                    is_error: false,
                    duration_ms: None,
                    raw_json,
                };
                let idx = items.len();
                pending_tools.insert(call_id.as_str().to_owned(), idx);
                items.push((
                    env.timestamp,
                    *order,
                    CallTraceItem::ToolExecution(Box::new(entry)),
                ));
                *order += 1;
            }
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                duration_ms,
            } => {
                if let Some(&idx) = pending_tools.get(call_id.as_str())
                    && let Some((_, _, CallTraceItem::ToolExecution(existing))) = items.get_mut(idx)
                {
                    existing.output = Some(output.content.clone());
                    existing.is_error = output.is_error;
                    existing.duration_ms = Some(*duration_ms);
                    if let Ok(res_val) = serde_json::to_value(env)
                        && let Ok(call_val) = serde_json::from_str::<Value>(&existing.raw_json)
                    {
                        let merged = serde_json::json!({
                            "tool_call": call_val,
                            "tool_result": res_val,
                        });
                        if let Ok(s) = serde_json::to_string(&merged) {
                            existing.raw_json = s;
                        }
                    }
                    continue;
                }
                let raw_json = serde_json::to_string(env).unwrap_or_default();
                let entry = ToolTraceEntry {
                    id: format!("tool-{}", env.id.as_str()),
                    call_id: call_id.as_str().to_owned(),
                    tool_name: tool_name.clone(),
                    timestamp: env.timestamp,
                    arguments: Value::Null,
                    output: Some(output.content.clone()),
                    is_error: output.is_error,
                    duration_ms: Some(*duration_ms),
                    raw_json,
                };
                items.push((
                    env.timestamp,
                    *order,
                    CallTraceItem::ToolExecution(Box::new(entry)),
                ));
                *order += 1;
            }
            EventPayload::HookDecision {
                stage,
                plugin_id,
                decision,
                reason,
            } if decision != "continue" => {
                let raw_json = serde_json::to_string(env).unwrap_or_default();
                let entry = ExternalTraceEntry {
                    id: format!("hook-{}", env.id.as_str()),
                    timestamp: env.timestamp,
                    kind_badge: format!("hook:{decision}"),
                    title: format!("{plugin_id} ({stage:?})"),
                    body: reason.clone().unwrap_or_default(),
                    is_error: decision == "block",
                    raw_json,
                };
                items.push((
                    env.timestamp,
                    *order,
                    CallTraceItem::ExternalEvent(Box::new(entry)),
                ));
                *order += 1;
            }
            EventPayload::UserInput { content, .. } if include_user_inputs => {
                let raw_json = serde_json::to_string(env).unwrap_or_default();
                let entry = ExternalTraceEntry {
                    id: format!("user-{}", env.id.as_str()),
                    timestamp: env.timestamp,
                    kind_badge: "user".to_owned(),
                    title: preview_single_line(content, 72),
                    body: content.clone(),
                    is_error: false,
                    raw_json,
                };
                items.push((
                    env.timestamp,
                    *order,
                    CallTraceItem::ExternalEvent(Box::new(entry)),
                ));
                *order += 1;
            }
            _ => {}
        }
    }
}

fn append_fallback_llm_calls(
    envelopes: &[EventEnvelope],
    items: &mut Vec<(DateTime<Utc>, usize, CallTraceItem)>,
    order: &mut usize,
) {
    let mut seq = 0u64;
    let mut pending_req: Option<(DateTime<Utc>, &EventEnvelope, TraceLlmRequest, usize)> = None;

    for env in envelopes {
        match &env.payload {
            EventPayload::ModelRequest {
                model,
                static_prefix_hash,
                message_count,
                visible_tools,
                reasoning_effort,
            } => {
                if let Some((ts, req_env, req, msg_cnt)) = pending_req.take() {
                    seq += 1;
                    items.push((
                        ts,
                        *order,
                        CallTraceItem::LlmCall(Box::new(LlmCallTraceEntry {
                            id: format!("ev-llm-{}", req_env.id.as_str()),
                            seq,
                            started_at: ts,
                            finished_at: None,
                            duration_ms: 0,
                            ttft_ms: None,
                            role: req_env.agent_id.as_str().to_owned(),
                            provider_id: "events.jsonl".to_owned(),
                            stream: false,
                            request: req,
                            response: None,
                            error: Some("No matching ModelResponse recorded in events.jsonl".to_owned()),
                            is_summary_fallback: true,
                            message_count_hint: msg_cnt,
                            raw_json: serde_json::to_string(req_env).unwrap_or_default(),
                        })),
                    ));
                    *order += 1;
                }
                pending_req = Some((
                    env.timestamp,
                    env,
                    TraceLlmRequest {
                        model: model.clone(),
                        prefix_hash: static_prefix_hash.clone(),
                        static_system_prefix: String::new(),
                        messages: Vec::new(),
                        tools: Vec::new(),
                        visible_tools: visible_tools.clone(),
                        reasoning_effort: *reasoning_effort,
                        cache_hint: None,
                        temperature: None,
                        max_tokens: None,
                        timeout_ms: None,
                    },
                    *message_count,
                ));
            }
            EventPayload::ModelResponse {
                model,
                content,
                reasoning_content,
                tool_calls,
                usage,
                finish_reason,
                ..
            } => {
                seq += 1;
                let (started_at, req, msg_cnt, raw_json) =
                    if let Some((ts, req_env, req, msg_cnt)) = pending_req.take() {
                        let merged = serde_json::json!({
                            "model_request": req_env,
                            "model_response": env,
                        });
                        (
                            ts,
                            req,
                            msg_cnt,
                            serde_json::to_string(&merged).unwrap_or_default(),
                        )
                    } else {
                        (
                            env.timestamp,
                            TraceLlmRequest {
                                model: model.clone(),
                                prefix_hash: String::new(),
                                static_system_prefix: String::new(),
                                messages: Vec::new(),
                                tools: Vec::new(),
                                visible_tools: Vec::new(),
                                reasoning_effort: None,
                                cache_hint: None,
                                temperature: None,
                                max_tokens: None,
                                timeout_ms: None,
                            },
                            0,
                            serde_json::to_string(env).unwrap_or_default(),
                        )
                    };
                let duration_ms = (env.timestamp - started_at).num_milliseconds().max(0) as u64;
                items.push((
                    started_at,
                    *order,
                    CallTraceItem::LlmCall(Box::new(LlmCallTraceEntry {
                        id: format!("ev-llm-{}", env.id.as_str()),
                        seq,
                        started_at,
                        finished_at: Some(env.timestamp),
                        duration_ms,
                        ttft_ms: None,
                        role: env.agent_id.as_str().to_owned(),
                        provider_id: "events.jsonl".to_owned(),
                        stream: false,
                        request: req,
                        response: Some(TraceLlmResponse {
                            model: model.clone(),
                            content: content.clone(),
                            reasoning_content: reasoning_content.clone(),
                            tool_calls: tool_calls.clone(),
                            usage: *usage,
                            finish_reason: finish_reason.clone(),
                        }),
                        error: None,
                        is_summary_fallback: true,
                        message_count_hint: msg_cnt,
                        raw_json,
                    })),
                ));
                *order += 1;
            }
            _ => {}
        }
    }
    if let Some((ts, req_env, req, msg_cnt)) = pending_req.take() {
        seq += 1;
        items.push((
            ts,
            *order,
            CallTraceItem::LlmCall(Box::new(LlmCallTraceEntry {
                id: format!("ev-llm-{}", req_env.id.as_str()),
                seq,
                started_at: ts,
                finished_at: None,
                duration_ms: 0,
                ttft_ms: None,
                role: req_env.agent_id.as_str().to_owned(),
                provider_id: "events.jsonl".to_owned(),
                stream: false,
                request: req,
                response: None,
                error: Some("Pending or interrupted ModelRequest".to_owned()),
                is_summary_fallback: true,
                message_count_hint: msg_cnt,
                raw_json: serde_json::to_string(req_env).unwrap_or_default(),
            })),
        ));
        *order += 1;
    }
}

fn append_acp_and_tool_events(
    envelopes: &[EventEnvelope],
    items: &mut Vec<(DateTime<Utc>, usize, CallTraceItem)>,
    order: &mut usize,
) {
    append_tool_and_hook_events(envelopes, items, order, true);
    for env in envelopes {
        if let EventPayload::ExternalAgentOutput {
            executor_id,
            stream,
            content,
            is_final,
        } = &env.payload
        {
            if content.trim().is_empty() {
                continue;
            }
            let badge = match stream.as_str() {
                "stdout" if *is_final => "acp:reply".to_owned(),
                "stdout" => "acp:stdout".to_owned(),
                "thought" => "acp:thought".to_owned(),
                "stderr" => "acp:stderr".to_owned(),
                "capability" => "acp:caps".to_owned(),
                other => format!("acp:{other}"),
            };
            let entry = ExternalTraceEntry {
                id: format!("acp-{}", env.id.as_str()),
                timestamp: env.timestamp,
                kind_badge: badge,
                title: format!("{executor_id} · {}", preview_single_line(content, 60)),
                body: content.clone(),
                is_error: stream == "stderr",
                raw_json: serde_json::to_string(env).unwrap_or_default(),
            };
            items.push((
                env.timestamp,
                *order,
                CallTraceItem::ExternalEvent(Box::new(entry)),
            ));
            *order += 1;
        }
    }
}

#[must_use]
pub fn format_trace_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[must_use]
pub fn format_trace_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.2}s", ms as f64 / 1_000.0)
    } else {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1_000;
        format!("{mins}m {secs}s")
    }
}

#[must_use]
pub fn preview_single_line(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Pretty-prints JSON and bounds displayed length for smooth GPUI rendering.
#[must_use]
pub fn bounded_pretty_json(raw: &str, max_chars: usize) -> (String, bool) {
    let pretty = serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| raw.to_owned());
    let mut chars = pretty.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        (format!("{head}\n… (preview truncated — use Copy for full JSON)"), true)
    } else {
        (head, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, ExecutorKind, ToolCallId, ToolOutput};

    #[test]
    fn loads_full_llm_trace_with_interleaved_tool_events_and_kpis() {
        let dir = tempfile::tempdir().expect("tempdir");
        let t0 = DateTime::parse_from_rfc3339("2026-12-09T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = DateTime::parse_from_rfc3339("2026-12-09T09:00:01Z")
            .unwrap()
            .with_timezone(&Utc);
        let t2 = DateTime::parse_from_rfc3339("2026-12-09T09:00:02Z")
            .unwrap()
            .with_timezone(&Utc);

        let rec = serde_json::json!({
            "schema_version": 1,
            "seq": 1,
            "call_id": "call-1",
            "started_at": t0,
            "finished_at": t1,
            "duration_ms": 1240,
            "ttft_ms": 310,
            "role": "worker",
            "provider_id": "anthropic",
            "stream": true,
            "request": {
                "model": "claude-sonnet-4",
                "prefix_hash": "a1b2c3d4",
                "static_system_prefix": "You are QioQio.",
                "messages": [{"role": "user", "content": "check sidebar"}],
                "tools": [],
                "visible_tools": ["read"]
            },
            "response": {
                "model": "claude-sonnet-4",
                "content": "Reading file.",
                "reasoning_content": "Let me inspect thread_row.rs",
                "tool_calls": [],
                "usage": {
                    "input_tokens": 1000,
                    "output_tokens": 200,
                    "cached_tokens": 700,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": 50
                },
                "finish_reason": "stop"
            }
        });
        fs::write(
            dir.path().join(LLM_TRACE_FILE_NAME),
            format!("{}\nnot-valid-json\n", serde_json::to_string(&rec).unwrap()),
        )
        .unwrap();

        let call_id = ToolCallId::from_string("tc-1");
        let mut ev_call = EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: call_id.clone(),
                tool_name: "read".to_owned(),
                arguments: serde_json::json!({"path": "Cargo.toml"}),
            },
        );
        ev_call.timestamp = t1;
        let mut ev_res = EventEnvelope::new(
            Some(ev_call.id.clone()),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id,
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("[workspace]"),
                duration_ms: 42,
            },
        );
        ev_res.timestamp = t2;
        fs::write(
            dir.path().join(EVENTS_LOG_FILE_NAME),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&ev_call).unwrap(),
                serde_json::to_string(&ev_res).unwrap()
            ),
        )
        .unwrap();

        let trace = load_session_call_trace(dir.path(), false);
        assert_eq!(trace.source_kind, TraceSourceKind::FullLlmTrace);
        assert_eq!(trace.llm_call_count, 1);
        assert_eq!(trace.tool_call_count, 1);
        assert_eq!(trace.total_input_tokens, 1000);
        assert_eq!(trace.total_output_tokens, 200);
        assert_eq!(trace.cache_hit_percent(), Some(70));
        assert_eq!(trace.items.len(), 2);
        assert!(trace.items[0].is_llm());
        assert!(trace.items[1].is_tool());
    }

    #[test]
    fn falls_back_to_events_jsonl_for_legacy_and_acp_sessions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ev_req = EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelRequest {
                model: "gpt-5".to_owned(),
                static_prefix_hash: "deadbeef".to_owned(),
                message_count: 3,
                visible_tools: vec!["read".to_owned()],
                reasoning_effort: Some(ReasoningEffort::High),
            },
        );
        let ev_resp = EventEnvelope::new(
            Some(ev_req.id.clone()),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "gpt-5".to_owned(),
                content: "Done.".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 500,
                    output_tokens: 80,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    reasoning_tokens: 0,
                },
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        );
        fs::write(
            dir.path().join(EVENTS_LOG_FILE_NAME),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&ev_req).unwrap(),
                serde_json::to_string(&ev_resp).unwrap()
            ),
        )
        .unwrap();

        let trace = load_session_call_trace(dir.path(), false);
        assert_eq!(trace.source_kind, TraceSourceKind::EventsFallback);
        assert_eq!(trace.llm_call_count, 1);
        match &trace.items[0] {
            CallTraceItem::LlmCall(c) => {
                assert!(c.is_summary_fallback);
                assert_eq!(c.message_count_hint, 3);
                assert_eq!(c.response.as_ref().unwrap().content, "Done.");
            }
            other => panic!("expected LlmCall, got {other:?}"),
        }

        let empty_dir = tempfile::tempdir().expect("empty");
        let empty_trace = load_session_call_trace(empty_dir.path(), true);
        assert_eq!(empty_trace.source_kind, TraceSourceKind::Empty);
        assert!(empty_trace.items.is_empty());
    }
}
