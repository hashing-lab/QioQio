use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::error::CoreResult;
use crate::types::{ReasoningEffort, TokenUsage, ToolCallId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Other(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    #[default]
    Off,
    Ephemeral,
    Ephemeral5m,
    Ephemeral1h,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHint {
    pub mode: CacheMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallSpec {
    pub call_id: ToolCallId,
    pub name: String,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_state: Option<Value>,
}

impl ToolCallSpec {
    pub fn new(call_id: ToolCallId, name: impl Into<String>, arguments: Value) -> Self {
        Self {
            call_id,
            name: name.into(),
            arguments,
            opaque_state: None,
        }
    }
}

struct CanonicalValueRef<'a>(&'a Value);

impl Serialize for CanonicalValueRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(b) => serializer.serialize_bool(*b),
            Value::Number(n) => n.serialize(serializer),
            Value::String(s) => serializer.serialize_str(s),
            Value::Array(arr) => {
                let mut seq = serializer.serialize_seq(Some(arr.len()))?;
                for item in arr {
                    seq.serialize_element(&CanonicalValueRef(item))?;
                }
                seq.end()
            }
            Value::Object(obj) => {
                let sorted: BTreeMap<&str, &Value> =
                    obj.iter().map(|(k, v)| (k.as_str(), v)).collect();
                let mut map = serializer.serialize_map(Some(sorted.len()))?;
                for (k, v) in sorted {
                    map.serialize_entry(k, &CanonicalValueRef(v))?;
                }
                map.end()
            }
        }
    }
}

/// Recursively sorts all `Value::Object` keys into `BTreeMap` order so JSON objects remain
/// deterministic even when `serde_json/preserve_order` is enabled across the workspace.
pub fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json_value).collect()),
        Value::Object(obj) => {
            let sorted: BTreeMap<&str, Value> = obj
                .iter()
                .map(|(k, v)| (k.as_str(), canonicalize_json_value(v)))
                .collect();
            let mut map = serde_json::Map::new();
            for (k, v) in sorted {
                map.insert(k.to_owned(), v);
            }
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// Serializes any `Value` with recursively sorted object keys regardless of `serde_json` features.
pub fn canonical_json_string(value: &Value) -> String {
    serde_json::to_string(&CanonicalValueRef(value)).unwrap_or_else(|_| "null".to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters_schema: BTreeMap<String, Value>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub deferred: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl ToolSpec {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters_schema: BTreeMap<String, Value>,
    ) -> Self {
        let canonical_schema = parameters_schema
            .into_iter()
            .map(|(k, v)| (k, canonicalize_json_value(&v)))
            .collect();
        Self {
            name: name.into(),
            description: description.into(),
            parameters_schema: canonical_schema,
            read_only: false,
            deferred: false,
            tags: Vec::new(),
        }
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn with_deferred(mut self, deferred: bool) -> Self {
        self.deferred = deferred;
        self
    }

    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    pub fn canonical_schema_json(&self) -> String {
        let sorted: BTreeMap<&str, CanonicalValueRef<'_>> = self
            .parameters_schema
            .iter()
            .map(|(k, v)| (k.as_str(), CanonicalValueRef(v)))
            .collect();
        serde_json::to_string(&sorted).unwrap_or_else(|_| "{}".to_owned())
    }
}

/// Deterministic 128-bit (two 64-bit FNV-1a lanes) hex digest over `static_system_prefix`
/// and full unmasked `tools` definitions.
pub fn hash_static_prefix(static_system_prefix: &str, tools: &[ToolSpec]) -> String {
    const OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME_A: u64 = 0x0100_0000_01b3;
    const OFFSET_B: u64 = 0x8422_2325_cbf2_9ce4;
    const PRIME_B: u64 = 0x01b3_0100_0000_0193;

    let mut ha = OFFSET_A;
    let mut hb = OFFSET_B;

    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            ha ^= u64::from(b);
            ha = ha.wrapping_mul(PRIME_A);
            hb = hb.wrapping_mul(PRIME_B);
            hb ^= u64::from(b);
        }
    };

    feed(static_system_prefix.as_bytes());
    feed(&[0xff]);
    for tool in tools {
        feed(tool.name.as_bytes());
        feed(&[0]);
        feed(tool.description.as_bytes());
        feed(&[0]);
        feed(tool.canonical_schema_json().as_bytes());
        feed(&[u8::from(tool.read_only), u8::from(tool.deferred)]);
        for tag in &tool.tags {
            feed(tag.as_bytes());
            feed(&[0]);
        }
        feed(&[0xff]);
    }

    format!("{ha:016x}{hb:016x}")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<ToolCallId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_state: Option<Value>,
}

/// Canonical `EventPayload::SteeringInject::source` prefix for append-only context
/// messages emitted by plugins during `before_model` (e.g., `plugin_context:m15_fact_cloud`).
///
/// Persisting these messages into conversation history and `EventLog` keeps wire requests
/// strictly append-only across turns and `--resume` (preventing Sliding Window Attention
/// and prefix KV-cache invalidation), while user-facing UIs and memory indexers can filter
/// them out cleanly via [`is_plugin_context_source`].
pub const PLUGIN_CONTEXT_SOURCE_PREFIX: &str = "plugin_context:";

const PLUGIN_CONTEXT_OPAQUE_KEY: &str = "qioqio_plugin_context_source";
const PLUGIN_CONTEXT_PERSISTED_KEY: &str = "qioqio_plugin_context_persisted";

pub fn is_plugin_context_source(source: &str) -> bool {
    source.starts_with(PLUGIN_CONTEXT_SOURCE_PREFIX)
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            opaque_state: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            opaque_state: None,
        }
    }

    /// Constructs a `Role::User` message emitted during `before_model` that `HarnessEngine`
    /// should persist append-only into conversation history and `EventLog`.
    pub fn plugin_context(source: impl Into<String>, content: impl Into<String>) -> Self {
        let mut msg = Self::user(content);
        let raw_source = source.into();
        let tagged = if is_plugin_context_source(&raw_source) {
            raw_source
        } else {
            format!("{PLUGIN_CONTEXT_SOURCE_PREFIX}{raw_source}")
        };
        msg.opaque_state = Some(serde_json::json!({ PLUGIN_CONTEXT_OPAQUE_KEY: tagged }));
        msg
    }

    /// Reconstructs an already-persisted `plugin_context:*` message (e.g., when replaying
    /// `EventPayload::SteeringInject` during `--resume` / Sticky Resume) so downstream
    /// plugins and wire adapters keep byte-identical behavior without re-persisting it.
    pub fn persisted_plugin_context(source: impl Into<String>, content: impl Into<String>) -> Self {
        let mut msg = Self::plugin_context(source, content);
        msg.mark_plugin_context_persisted();
        msg
    }

    /// Returns the canonical `plugin_context:*` source tag for any plugin-injected context
    /// message (both newly emitted and already persisted).
    pub fn plugin_context_source(&self) -> Option<&str> {
        self.opaque_state
            .as_ref()
            .and_then(|v| v.get(PLUGIN_CONTEXT_OPAQUE_KEY))
            .and_then(Value::as_str)
            .filter(|s| is_plugin_context_source(s))
    }

    /// Returns the canonical `plugin_context:*` source tag ONLY if this message has not yet
    /// been persisted into `EventLog` and conversation history by `HarnessEngine`.
    pub fn unpersisted_plugin_context_source(&self) -> Option<&str> {
        let persisted = self
            .opaque_state
            .as_ref()
            .and_then(|v| v.get(PLUGIN_CONTEXT_PERSISTED_KEY))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if persisted {
            None
        } else {
            self.plugin_context_source()
        }
    }

    /// Marks a `plugin_context` message as already persisted into `EventLog` and `messages`.
    pub fn mark_plugin_context_persisted(&mut self) {
        if let Some(Value::Object(map)) = self.opaque_state.as_mut()
            && map.contains_key(PLUGIN_CONTEXT_OPAQUE_KEY)
        {
            map.insert(PLUGIN_CONTEXT_PERSISTED_KEY.to_owned(), Value::Bool(true));
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            opaque_state: None,
        }
    }

    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCallSpec>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls,
            reasoning_content: None,
            opaque_state: None,
        }
    }

    pub fn tool_result(
        call_id: ToolCallId,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_call_id: Some(call_id),
            tool_name: Some(tool_name.into()),
            tool_calls: Vec::new(),
            reasoning_content: None,
            opaque_state: None,
        }
    }

    pub fn tool(
        call_id: ToolCallId,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self::tool_result(call_id, tool_name, content)
    }

    /// Returns `true` when this message carries cryptographic provider thought signatures
    /// (e.g. Anthropic extended-thinking signatures or Gemini `thoughtSignature` tokens)
    /// that must remain paired with its reasoning/opaque parts for wire validity.
    pub fn has_thought_signature(&self) -> bool {
        fn value_has_sig(val: &Value) -> bool {
            if val
                .get("thought_signatures")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                })
            {
                return true;
            }
            if val
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || val
                    .get("thought_signature")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                return true;
            }
            if let Some(parts) = val.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if part
                        .get("ThoughtSignature")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    {
                        return true;
                    }
                    if part
                        .get("ToolCall")
                        .and_then(|tc| tc.get("thought_signatures"))
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter()
                                .any(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                        })
                    {
                        return true;
                    }
                }
            }
            false
        }

        if self.opaque_state.as_ref().is_some_and(value_has_sig) {
            return true;
        }
        self.tool_calls
            .iter()
            .any(|tc| tc.opaque_state.as_ref().is_some_and(value_has_sig))
    }

    /// Strips unsigned plaintext `reasoning_content` (and any unsigned `ReasoningContent` parts
    /// inside `opaque_state.parts`) from an assistant message while leaving cryptographic
    /// thought-signature turns untouched. Returns `true` if any reasoning payload was removed.
    pub fn strip_unsigned_reasoning(&mut self) -> bool {
        if self.role != Role::Assistant || self.has_thought_signature() {
            return false;
        }
        let mut stripped = false;
        if self.reasoning_content.take().is_some_and(|r| !r.is_empty()) {
            stripped = true;
        }
        if let Some(Value::Object(map)) = self.opaque_state.as_mut()
            && let Some(Value::Array(parts)) = map.get_mut("parts")
        {
            let before = parts.len();
            parts.retain(|part| part.get("ReasoningContent").is_none());
            if parts.len() != before {
                stripped = true;
            }
            if parts.is_empty() {
                map.retain(|k, v| k == "response_id" && !v.is_null());
            }
        }
        if let Some(Value::Object(map)) = self.opaque_state.as_ref()
            && (map.is_empty() || map.values().all(Value::is_null))
        {
            self.opaque_state = None;
        }
        stripped
    }
}

/// Returns the index of the latest genuine `Role::User` message (excluding append-only
/// `plugin_context:*` steering notes injected mid-tool-loop).
pub fn last_real_user_message_index(messages: &[ChatMessage]) -> Option<usize> {
    messages
        .iter()
        .rposition(|m| m.role == Role::User && m.plugin_context_source().is_none())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmRequest {
    pub model: String,
    pub static_system_prefix: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_tool_mask: Option<BTreeSet<String>>,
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

impl LlmRequest {
    pub fn effective_tools(&self) -> Vec<&ToolSpec> {
        match &self.visible_tool_mask {
            Some(mask) => self
                .tools
                .iter()
                .filter(|t| mask.contains(&t.name))
                .collect(),
            None => self.tools.iter().filter(|t| !t.deferred).collect(),
        }
    }

    pub fn prefix_hash(&self) -> String {
        hash_static_prefix(&self.static_system_prefix, &self.tools)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmResponse {
    pub model: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallSpec>,
    pub usage: TokenUsage,
    pub finish_reason: FinishReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_state: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LlmStreamChunk {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallDelta {
        index: usize,
        call_id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    /// Signals that the active streaming attempt was rolled back (e.g. refusal retry
    /// or cross-model degradation) and a replacement attempt is about to stream cleanly.
    Reset {
        reason: String,
    },
    Done(LlmResponse),
}

pub type LlmStream = tokio::sync::mpsc::Receiver<CoreResult<LlmStreamChunk>>;

/// A live update for a model request. Only an accepted response goes to the event log.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ModelStreamUpdate {
    Delta(LlmStreamChunk),
    /// Clears the live preview before a replacement attempt streams under the same request.
    Reset {
        reason: String,
    },
    Discard,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn provider_id(&self) -> &str;

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse>;

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let result = self.complete(request).await;
        tokio::spawn(async move {
            match result {
                Ok(resp) => {
                    if let Some(reasoning) = &resp.reasoning_content
                        && !reasoning.is_empty()
                        && tx
                            .send(Ok(LlmStreamChunk::ReasoningDelta(reasoning.clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    if !resp.content.is_empty()
                        && tx
                            .send(Ok(LlmStreamChunk::TextDelta(resp.content.clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests;
