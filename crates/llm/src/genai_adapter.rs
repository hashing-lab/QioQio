use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use genai::Client;
use genai::adapter::AdapterKind;
use genai::chat::{
    CacheControl, ChatMessage as GenaiMessage, ChatOptions, ChatRequest, ChatResponse,
    ChatStreamEvent, ContentPart, MessageContent, ReasoningEffort as GenaiReasoningEffort,
    StopReason, StreamEnd, Tool, ToolCall, ToolResponse, Usage,
};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::{ModelIden, ServiceTarget};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use qioqio_core::{
    CacheHint, CacheMode, ChatMessage, CoreError, CoreResult, FinishReason, LlmProvider,
    LlmRequest, LlmResponse, LlmStream, LlmStreamChunk, ReasoningEffort, Role, TokenUsage,
    ToolCallSpec, ToolSpec, canonicalize_json_value,
};

use crate::error::map_genai_error;

const OPAQUE_STATE_VERSION: u64 = 1;

/// Pure-Rust endpoint/auth/adapter override configuration that shields callers from `genai` types.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointOverride {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    /// Optional `genai` adapter kind string (e.g., `"openai"`, `"openai_resp"`, `"anthropic"`, `"gemini"`, `"ollama"`).
    pub adapter_kind: Option<String>,
    pub model_override: Option<String>,
}

impl EndpointOverride {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_adapter_kind(mut self, adapter_kind: impl Into<String>) -> Self {
        self.adapter_kind = Some(adapter_kind.into());
        self
    }

    pub fn with_model_override(mut self, model_override: impl Into<String>) -> Self {
        self.model_override = Some(model_override.into());
        self
    }

    fn validate(&self) -> CoreResult<()> {
        if let Some(kind) = &self.adapter_kind {
            parse_adapter_kind(kind)?;
        }
        if let Some(url) = &self.base_url
            && url.trim().is_empty()
        {
            return Err(CoreError::Model(
                "[permanent:client] endpoint base_url cannot be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Configuration for [`GenaiLlmProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenaiProviderConfig {
    pub provider_id: String,
    pub default_endpoint: Option<EndpointOverride>,
    /// Longest-prefix overrides keyed by model prefix (e.g. `"claude-"`, `"gpt-5"`).
    pub per_prefix_overrides: BTreeMap<String, EndpointOverride>,
    pub capture_reasoning_content: bool,
    pub normalize_reasoning_content: bool,
    pub default_cache_hint: Option<CacheHint>,
    pub use_previous_response_id: bool,
}

impl Default for GenaiProviderConfig {
    fn default() -> Self {
        Self {
            provider_id: "genai".to_owned(),
            default_endpoint: None,
            per_prefix_overrides: BTreeMap::new(),
            capture_reasoning_content: true,
            normalize_reasoning_content: false,
            default_cache_hint: None,
            use_previous_response_id: false,
        }
    }
}

impl GenaiProviderConfig {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            ..Self::default()
        }
    }

    pub fn with_endpoint(mut self, endpoint: EndpointOverride) -> Self {
        self.default_endpoint = Some(endpoint);
        self
    }

    pub fn with_prefix_override(
        mut self,
        prefix: impl Into<String>,
        endpoint: EndpointOverride,
    ) -> Self {
        self.per_prefix_overrides.insert(prefix.into(), endpoint);
        self
    }

    pub fn with_capture_reasoning_content(mut self, capture: bool) -> Self {
        self.capture_reasoning_content = capture;
        self
    }

    pub fn with_normalize_reasoning_content(mut self, normalize: bool) -> Self {
        self.normalize_reasoning_content = normalize;
        self
    }

    pub fn with_default_cache_hint(mut self, hint: CacheHint) -> Self {
        self.default_cache_hint = Some(hint);
        self
    }

    pub fn with_previous_response_id(mut self, enabled: bool) -> Self {
        self.use_previous_response_id = enabled;
        self
    }
}

/// Thin `LlmProvider` adapter backed by `genai = "0.7.5"`.
///
/// All `genai` types remain strictly private to this module.
pub struct GenaiLlmProvider {
    config: GenaiProviderConfig,
    client: Client,
}

impl std::fmt::Debug for GenaiLlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenaiLlmProvider")
            .field("provider_id", &self.config.provider_id)
            .field("capture_reasoning_content", &self.config.capture_reasoning_content)
            .field("has_default_endpoint", &self.config.default_endpoint.is_some())
            .field("prefix_override_count", &self.config.per_prefix_overrides.len())
            .finish()
    }
}

impl GenaiLlmProvider {
    pub fn new(config: GenaiProviderConfig) -> CoreResult<Self> {
        if let Some(ep) = &config.default_endpoint {
            ep.validate()?;
        }
        for ep in config.per_prefix_overrides.values() {
            ep.validate()?;
        }

        let mut builder = Client::builder();
        if config.default_endpoint.is_some() || !config.per_prefix_overrides.is_empty() {
            let default_ep = config.default_endpoint.clone();
            let prefix_eps: Vec<(String, EndpointOverride)> = config
                .per_prefix_overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            let resolver = ServiceTargetResolver::from_resolver_fn(
                move |mut target: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                    let model_str = target.model.model_name.to_string();
                    let matched_prefix = prefix_eps
                        .iter()
                        .filter(|(prefix, _)| model_str.starts_with(prefix.as_str()))
                        .max_by_key(|(prefix, _)| prefix.len())
                        .map(|(_, ep)| ep);

                    if let Some(ep) = matched_prefix.or(default_ep.as_ref()) {
                        apply_endpoint_override(&mut target, ep);
                    }
                    Ok(target)
                },
            );
            builder = builder.with_service_target_resolver(resolver);
        }

        let client = builder.build().map_err(map_genai_error)?;
        Ok(Self { config, client })
    }

    pub fn with_default_client() -> CoreResult<Self> {
        Self::new(GenaiProviderConfig::default())
    }

    pub fn config(&self) -> &GenaiProviderConfig {
        &self.config
    }
}

fn parse_adapter_kind(raw: &str) -> CoreResult<AdapterKind> {
    let normalized = raw.trim().to_ascii_lowercase();
    AdapterKind::from_lower_str(&normalized).ok_or_else(|| {
        CoreError::Model(format!(
            "[permanent:client] unknown genai adapter_kind '{raw}'"
        ))
    })
}

fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

fn apply_endpoint_override(target: &mut ServiceTarget, ep: &EndpointOverride) {
    if let Some(base_url) = &ep.base_url {
        target.endpoint = Endpoint::from_owned(ensure_trailing_slash(base_url));
    }
    if let Some(api_key) = &ep.api_key {
        target.auth = AuthData::from_single(api_key.clone());
    }
    let next_kind = ep
        .adapter_kind
        .as_deref()
        .and_then(|s| AdapterKind::from_lower_str(&s.trim().to_ascii_lowercase()))
        .unwrap_or(target.model.adapter_kind);
    let next_model = ep
        .model_override
        .as_deref()
        .unwrap_or(&target.model.model_name)
        .to_owned();
    target.model = ModelIden::new(next_kind, next_model);
}

fn canonical_tool_schema(spec: &ToolSpec) -> Value {
    if spec.parameters_schema.is_empty() {
        json!({
            "type": "object",
            "properties": {}
        })
    } else {
        let mut map = serde_json::Map::new();
        for (k, v) in &spec.parameters_schema {
            map.insert(k.clone(), canonicalize_json_value(v));
        }
        Value::Object(map)
    }
}

fn to_genai_tool(spec: &ToolSpec) -> Tool {
    Tool::new(spec.name.clone())
        .with_description(spec.description.clone())
        .with_schema(canonical_tool_schema(spec))
}

fn extract_thought_signatures(opaque_state: Option<&Value>) -> Vec<String> {
    let Some(val) = opaque_state else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("thought_signatures").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str()
                && !s.is_empty()
            {
                out.push(s.to_owned());
            }
        }
    }
    if let Some(single) = val.get("thoughtSignature").and_then(Value::as_str)
        && !single.is_empty()
    {
        out.push(single.to_owned());
    }
    if let Some(single) = val.get("thought_signature").and_then(Value::as_str)
        && !single.is_empty()
    {
        out.push(single.to_owned());
    }
    out
}

fn to_genai_tool_call(call: &ToolCallSpec) -> ToolCall {
    let sigs = extract_thought_signatures(call.opaque_state.as_ref());
    ToolCall {
        call_id: call.call_id.as_str().to_owned(),
        fn_name: call.name.clone(),
        fn_arguments: canonicalize_json_value(&call.arguments),
        thought_signatures: (!sigs.is_empty()).then_some(sigs),
    }
}

fn to_genai_message(msg: &ChatMessage) -> GenaiMessage {
    match msg.role {
        Role::System => GenaiMessage::system(msg.content.clone()),
        Role::User => GenaiMessage::user(msg.content.clone()),
        Role::Tool => {
            let call_id = msg
                .tool_call_id
                .as_ref()
                .map(|id| id.as_str().to_owned())
                .unwrap_or_default();
            let mut response = ToolResponse::new(call_id, msg.content.clone());
            if let Some(tool_name) = &msg.tool_name {
                response = response.with_fn_name(tool_name.clone());
            }
            GenaiMessage::from(response)
        }
        Role::Assistant => {
            if let Some(opaque) = &msg.opaque_state
                && opaque.get("genai_v").and_then(Value::as_u64) == Some(OPAQUE_STATE_VERSION)
                && let Some(parts_val) = opaque.get("parts")
                && let Ok(parts) = serde_json::from_value::<Vec<ContentPart>>(parts_val.clone())
                && !parts.is_empty()
            {
                return GenaiMessage::assistant(MessageContent::from_parts(parts));
            }

            let turn_sigs = extract_thought_signatures(msg.opaque_state.as_ref());
            let tool_calls: Vec<ToolCall> = msg.tool_calls.iter().map(to_genai_tool_call).collect();

            if !turn_sigs.is_empty()
                && msg.content.is_empty()
                && msg.reasoning_content.is_none()
                && !tool_calls.is_empty()
            {
                return GenaiMessage::assistant_tool_calls_with_thoughts(tool_calls, turn_sigs);
            }

            let mut parts: Vec<ContentPart> = turn_sigs
                .into_iter()
                .map(ContentPart::ThoughtSignature)
                .collect();
            if let Some(reasoning) = &msg.reasoning_content
                && !reasoning.is_empty()
            {
                parts.push(ContentPart::ReasoningContent(reasoning.clone()));
            }
            if !msg.content.is_empty() {
                parts.push(ContentPart::Text(msg.content.clone()));
            }
            for tc in tool_calls {
                parts.push(ContentPart::ToolCall(tc));
            }

            if parts.is_empty() {
                GenaiMessage::assistant("")
            } else {
                GenaiMessage::assistant(MessageContent::from_parts(parts))
            }
        }
    }
}

fn to_genai_request(req: &LlmRequest, use_previous_response_id: bool) -> ChatRequest {
    let messages: Vec<GenaiMessage> = req.messages.iter().map(to_genai_message).collect();
    let mut chat_req = ChatRequest::new(messages);

    if !req.static_system_prefix.is_empty() {
        chat_req = chat_req.with_system(req.static_system_prefix.clone());
    }

    let effective_tools = req.effective_tools();
    if !effective_tools.is_empty() {
        let tools: Vec<Tool> = effective_tools.into_iter().map(to_genai_tool).collect();
        chat_req = chat_req.with_tools(tools);
    }

    if use_previous_response_id
        && let Some(prev_id) = req
            .messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant)
            .find_map(|m| {
                m.opaque_state
                    .as_ref()
                    .and_then(|v| v.get("response_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    {
        chat_req = chat_req.with_previous_response_id(prev_id).with_store(true);
    }

    chat_req
}

fn map_reasoning_effort(effort: ReasoningEffort) -> GenaiReasoningEffort {
    match effort {
        ReasoningEffort::Zero => GenaiReasoningEffort::Zero,
        ReasoningEffort::Minimal => GenaiReasoningEffort::Minimal,
        ReasoningEffort::Low => GenaiReasoningEffort::Low,
        ReasoningEffort::Medium => GenaiReasoningEffort::Medium,
        ReasoningEffort::High => GenaiReasoningEffort::High,
        ReasoningEffort::Max => GenaiReasoningEffort::Max,
    }
}

fn map_cache_mode(mode: CacheMode) -> Option<CacheControl> {
    match mode {
        CacheMode::Off => None,
        CacheMode::Ephemeral => Some(CacheControl::Ephemeral),
        CacheMode::Ephemeral5m => Some(CacheControl::Ephemeral5m),
        CacheMode::Ephemeral1h => Some(CacheControl::Ephemeral1h),
    }
}

fn to_genai_options(req: &LlmRequest, config: &GenaiProviderConfig, streaming: bool) -> ChatOptions {
    let mut opts = ChatOptions::default()
        .with_capture_reasoning_content(config.capture_reasoning_content)
        .with_normalize_reasoning_content(config.normalize_reasoning_content);

    if streaming {
        opts = opts
            .with_capture_usage(true)
            .with_capture_content(true)
            .with_capture_tool_calls(true);
        if let Some(timeout_ms) = req.timeout_ms {
            let dur = Duration::from_millis(timeout_ms);
            opts = opts
                .with_stream_header_timeout(dur)
                .with_stream_read_timeout(dur);
        }
    }

    if let Some(temp) = req.temperature {
        opts = opts.with_temperature(f64::from(temp));
    }
    if let Some(max_tokens) = req.max_tokens {
        opts = opts.with_max_tokens(max_tokens);
    }
    if let Some(effort) = req.reasoning_effort {
        opts = opts.with_reasoning_effort(map_reasoning_effort(effort));
    }
    if let Some(cache_hint) = req.cache_hint.as_ref().or(config.default_cache_hint.as_ref()) {
        if let Some(cc) = map_cache_mode(cache_hint.mode) {
            opts = opts.with_cache_control(cc);
        }
        if let Some(key) = &cache_hint.cache_key {
            opts = opts.with_prompt_cache_key(key.clone());
        }
    }

    opts
}

fn map_usage(usage: &Usage) -> TokenUsage {
    let to_u64 = |v: Option<i32>| -> u64 { v.and_then(|n| u64::try_from(n).ok()).unwrap_or(0) };
    TokenUsage {
        input_tokens: to_u64(usage.prompt_tokens),
        output_tokens: to_u64(usage.completion_tokens),
        cached_tokens: to_u64(
            usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens),
        ),
        cache_creation_tokens: to_u64(
            usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cache_creation_tokens),
        ),
        reasoning_tokens: to_u64(
            usage
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens),
        ),
    }
}

fn map_stop_reason(stop_reason: Option<StopReason>, has_tool_calls: bool) -> FinishReason {
    match stop_reason {
        Some(StopReason::Completed(_)) => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some(StopReason::ToolCall(_)) => FinishReason::ToolCalls,
        Some(StopReason::MaxTokens(_)) => FinishReason::Length,
        Some(StopReason::ContentFilter(_)) => FinishReason::ContentFilter,
        Some(StopReason::StopSequence(s)) => FinishReason::Other(format!("stop_sequence:{s}")),
        Some(StopReason::Other(s)) => FinishReason::Other(s),
        None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
    }
}

fn map_tool_call_out(tc: &ToolCall) -> ToolCallSpec {
    let opaque_state = tc
        .thought_signatures
        .as_ref()
        .filter(|sigs| !sigs.is_empty())
        .map(|sigs| json!({ "thought_signatures": sigs }));
    ToolCallSpec {
        call_id: tc.call_id.clone().into(),
        name: tc.fn_name.clone(),
        arguments: tc.fn_arguments.clone(),
        opaque_state,
    }
}

fn build_opaque_state(content: &MessageContent, response_id: Option<&str>) -> Option<Value> {
    let has_continuation_parts =
        content.contains_thought_signature() || content.contains_custom();
    if !has_continuation_parts && response_id.is_none() {
        return None;
    }
    match serde_json::to_value(content.parts()) {
        Ok(parts_val) => Some(json!({
            "genai_v": OPAQUE_STATE_VERSION,
            "parts": parts_val,
            "response_id": response_id,
        })),
        Err(err) => {
            warn!("failed to serialize genai content parts into opaque_state: {err}");
            response_id.map(|id| json!({ "response_id": id }))
        }
    }
}

fn from_genai_response(resp: ChatResponse, requested_model: &str) -> LlmResponse {
    let content = resp.content.joined_texts().unwrap_or_default();
    let reasoning_content = resp
        .reasoning_content
        .clone()
        .or_else(|| resp.content.joined_reasoning_content());
    let tool_calls: Vec<ToolCallSpec> = resp
        .content
        .tool_calls()
        .into_iter()
        .map(map_tool_call_out)
        .collect();
    let finish_reason = map_stop_reason(resp.stop_reason, !tool_calls.is_empty());
    let opaque_state = build_opaque_state(&resp.content, resp.response_id.as_deref());
    let provider_model = resp.provider_model_iden.model_name.to_string();
    let model = if provider_model.is_empty() {
        requested_model.to_owned()
    } else {
        provider_model
    };

    LlmResponse {
        model,
        content,
        reasoning_content,
        tool_calls,
        usage: map_usage(&resp.usage),
        finish_reason,
        opaque_state,
    }
}

fn from_stream_end(end: StreamEnd, resolved_model: &str) -> LlmResponse {
    let content = end
        .captured_content
        .as_ref()
        .and_then(MessageContent::joined_texts)
        .unwrap_or_default();
    let reasoning_content = end.captured_reasoning_content.clone().or_else(|| {
        end.captured_content
            .as_ref()
            .and_then(MessageContent::joined_reasoning_content)
    });
    let tool_calls: Vec<ToolCallSpec> = end
        .captured_content
        .as_ref()
        .map(|c| c.tool_calls().into_iter().map(map_tool_call_out).collect())
        .unwrap_or_default();
    let finish_reason = map_stop_reason(end.captured_stop_reason, !tool_calls.is_empty());
    let opaque_state = end
        .captured_content
        .as_ref()
        .and_then(|c| build_opaque_state(c, end.captured_response_id.as_deref()))
        .or_else(|| {
            end.captured_response_id
                .as_ref()
                .map(|id| json!({ "response_id": id }))
        });
    let usage = end
        .captured_usage
        .as_ref()
        .map(map_usage)
        .unwrap_or_default();

    LlmResponse {
        model: resolved_model.to_owned(),
        content,
        reasoning_content,
        tool_calls,
        usage,
        finish_reason,
        opaque_state,
    }
}

#[derive(Default)]
struct ToolCallTrack {
    call_id: String,
    emitted_len: usize,
    object_emitted: bool,
}

fn extract_incremental_delta(
    tracks: &mut Vec<ToolCallTrack>,
    tc: &ToolCall,
) -> (usize, Option<String>, Option<String>, String) {
    let slot_idx = if !tc.call_id.is_empty() {
        if let Some(pos) = tracks.iter().position(|t| t.call_id == tc.call_id) {
            pos
        } else {
            tracks.push(ToolCallTrack {
                call_id: tc.call_id.clone(),
                emitted_len: 0,
                object_emitted: false,
            });
            tracks.len() - 1
        }
    } else if tracks.is_empty() {
        tracks.push(ToolCallTrack::default());
        0
    } else {
        tracks.len() - 1
    };

    let track = &mut tracks[slot_idx];
    let arguments_delta = match &tc.fn_arguments {
        Value::String(acc) => {
            if acc.len() >= track.emitted_len && acc.is_char_boundary(track.emitted_len) {
                let delta = acc[track.emitted_len..].to_owned();
                track.emitted_len = acc.len();
                delta
            } else {
                track.emitted_len = acc.len();
                acc.clone()
            }
        }
        Value::Null => String::new(),
        other => {
            if track.object_emitted {
                String::new()
            } else {
                track.object_emitted = true;
                qioqio_core::canonical_json_string(other)
            }
        }
    };

    let call_id = (!tc.call_id.is_empty()).then(|| tc.call_id.clone());
    let name = (!tc.fn_name.is_empty()).then(|| tc.fn_name.clone());
    (slot_idx, call_id, name, arguments_delta)
}

enum EventAction {
    Continue,
    Finish,
}

async fn process_stream_event(
    event: ChatStreamEvent,
    tracks: &mut Vec<ToolCallTrack>,
    resolved_model: &str,
    tx: &tokio::sync::mpsc::Sender<CoreResult<LlmStreamChunk>>,
) -> EventAction {
    match event {
        ChatStreamEvent::Start
        | ChatStreamEvent::Heartbeat
        | ChatStreamEvent::ThoughtSignatureChunk(_) => EventAction::Continue,
        ChatStreamEvent::Chunk(chunk) => {
            if !chunk.content.is_empty()
                && tx
                    .send(Ok(LlmStreamChunk::TextDelta(chunk.content)))
                    .await
                    .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        ChatStreamEvent::ReasoningChunk(chunk) => {
            if !chunk.content.is_empty()
                && tx
                    .send(Ok(LlmStreamChunk::ReasoningDelta(chunk.content)))
                    .await
                    .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        ChatStreamEvent::ToolCallChunk(chunk) => {
            let (index, call_id, name, arguments_delta) =
                extract_incremental_delta(tracks, &chunk.tool_call);
            if tx
                .send(Ok(LlmStreamChunk::ToolCallDelta {
                    index,
                    call_id,
                    name,
                    arguments_delta,
                }))
                .await
                .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        ChatStreamEvent::End(end) => {
            let resp = from_stream_end(end, resolved_model);
            let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
            EventAction::Finish
        }
    }
}

#[async_trait]
impl LlmProvider for GenaiLlmProvider {
    fn provider_id(&self) -> &str {
        &self.config.provider_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let model = request.model.clone();
        let chat_req = to_genai_request(&request, self.config.use_previous_response_id);
        let options = to_genai_options(&request, &self.config, false);

        let fut = self.client.exec_chat(model.as_str(), chat_req, Some(&options));
        let resp = match request.timeout_ms {
            Some(ms) => tokio::time::timeout(Duration::from_millis(ms), fut)
                .await
                .map_err(|_| {
                    CoreError::Model(format!(
                        "[transient:timeout] request timed out after {ms}ms"
                    ))
                })?
                .map_err(map_genai_error)?,
            None => fut.await.map_err(map_genai_error)?,
        };

        Ok(from_genai_response(resp, &model))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let model = request.model.clone();
        let chat_req = to_genai_request(&request, self.config.use_previous_response_id);
        let options = to_genai_options(&request, &self.config, true);

        let deadline = request
            .timeout_ms
            .map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms));

        let fut = self
            .client
            .exec_chat_stream(model.as_str(), chat_req, Some(&options));
        let stream_resp = match deadline {
            Some(dl) => tokio::time::timeout_at(dl, fut)
                .await
                .map_err(|_| {
                    CoreError::Model(format!(
                        "[transient:timeout] stream handshake timed out after {}ms",
                        request.timeout_ms.unwrap_or(0)
                    ))
                })?
                .map_err(map_genai_error)?,
            None => fut.await.map_err(map_genai_error)?,
        };

        let resolved_model = {
            let name = stream_resp.model_iden.model_name.to_string();
            if name.is_empty() { model } else { name }
        };

        let mut genai_stream = stream_resp.stream;

        // `genai::EventSourceStream` emits a synthetic `ChatStreamEvent::Start` before
        // executing the underlying HTTP request. Advance past `Start` / `Heartbeat` until
        // the first real response event, error, timeout, or EOF arrives.
        let first_event = loop {
            let next_fut = genai_stream.next();
            let item = match deadline {
                Some(dl) => tokio::time::timeout_at(dl, next_fut)
                    .await
                    .map_err(|_| {
                        CoreError::Model(format!(
                            "[transient:timeout] stream handshake timed out after {}ms",
                            request.timeout_ms.unwrap_or(0)
                        ))
                    })?,
                None => next_fut.await,
            };

            match item {
                Some(Ok(ChatStreamEvent::Start | ChatStreamEvent::Heartbeat)) => continue,
                Some(Ok(event)) => break event,
                Some(Err(err)) => return Err(map_genai_error(err)),
                None => {
                    return Err(CoreError::Model(
                        "[transient:network] stream closed before StreamEnd event".to_owned(),
                    ));
                }
            }
        };

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let mut tracks: Vec<ToolCallTrack> = Vec::new();
        if matches!(
            process_stream_event(first_event, &mut tracks, &resolved_model, &tx).await,
            EventAction::Finish
        ) {
            return Ok(rx);
        }

        tokio::spawn(async move {
            while let Some(item) = genai_stream.next().await {
                match item {
                    Ok(event) => {
                        if matches!(
                            process_stream_event(event, &mut tracks, &resolved_model, &tx).await,
                            EventAction::Finish
                        ) {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(map_genai_error(err))).await;
                        return;
                    }
                }
            }

            let _ = tx
                .send(Err(CoreError::Model(
                    "[transient:network] stream closed before StreamEnd event".to_owned(),
                )))
                .await;
        });

        Ok(rx)
    }
}
