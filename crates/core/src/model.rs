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
    Done(LlmResponse),
}

pub type LlmStream = tokio::sync::mpsc::Receiver<CoreResult<LlmStreamChunk>>;

/// A live update for a model request. Only an accepted response goes to the event log.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ModelStreamUpdate {
    Delta(LlmStreamChunk),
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
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_spec_canonical_json_nested_key_ordering() {
        let mut obj1 = serde_json::Map::new();
        let mut inner1 = serde_json::Map::new();
        inner1.insert("b".to_owned(), json!(1));
        inner1.insert("a".to_owned(), json!(2));
        obj1.insert("z".to_owned(), Value::Object(inner1));
        obj1.insert("a".to_owned(), json!(0));

        let mut obj2 = serde_json::Map::new();
        let mut inner2 = serde_json::Map::new();
        inner2.insert("a".to_owned(), json!(2));
        inner2.insert("b".to_owned(), json!(1));
        obj2.insert("a".to_owned(), json!(0));
        obj2.insert("z".to_owned(), Value::Object(inner2));

        let v1 = Value::Object(obj1);
        let v2 = Value::Object(obj2);
        assert_eq!(canonical_json_string(&v1), canonical_json_string(&v2));
        assert_eq!(canonical_json_string(&v1), r#"{"a":0,"z":{"a":2,"b":1}}"#);

        let mut schema1 = BTreeMap::new();
        schema1.insert("properties".to_owned(), v1);
        schema1.insert("type".to_owned(), json!("object"));

        let mut schema2 = BTreeMap::new();
        schema2.insert("type".to_owned(), json!("object"));
        schema2.insert("properties".to_owned(), v2);

        let spec1 = ToolSpec::new("t", "desc", schema1);
        let spec2 = ToolSpec::new("t", "desc", schema2);
        assert_eq!(spec1.canonical_schema_json(), spec2.canonical_schema_json());
        assert_eq!(
            serde_json::to_string(&spec1).unwrap(),
            serde_json::to_string(&spec2).unwrap()
        );
    }

    #[test]
    fn hash_static_prefix_invariant_under_tool_mask() {
        let t1 = ToolSpec::new("read", "Read file", BTreeMap::new()).with_read_only(true);
        let t2 = ToolSpec::new("write", "Write file", BTreeMap::new());
        let mut req = LlmRequest {
            model: "test-model".to_owned(),
            static_system_prefix: "You are a helpful agent.".to_owned(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![t1.clone(), t2.clone()],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let h1 = req.prefix_hash();
        req.visible_tool_mask = Some(["read".to_owned()].into_iter().collect());
        let h2 = req.prefix_hash();
        assert_eq!(h1, h2);

        req.static_system_prefix = "Different prefix.".to_owned();
        let h3 = req.prefix_hash();
        assert_ne!(h1, h3);

        req.static_system_prefix = "You are a helpful agent.".to_owned();
        req.tools = vec![t1];
        let h4 = req.prefix_hash();
        assert_ne!(h1, h4);
    }

    #[test]
    fn effective_tools_filters_mask_and_deferred() {
        let t1 = ToolSpec::new("alpha", "a", BTreeMap::new());
        let t2 = ToolSpec::new("beta", "b", BTreeMap::new()).with_deferred(true);
        let t3 = ToolSpec::new("gamma", "c", BTreeMap::new());

        let mut req = LlmRequest {
            model: "m".to_owned(),
            static_system_prefix: "prefix".to_owned(),
            messages: vec![],
            tools: vec![t1, t2, t3],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let names: Vec<&str> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "gamma"]);

        req.visible_tool_mask = Some(["beta".to_owned(), "gamma".to_owned()].into_iter().collect());
        let masked_names: Vec<&str> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(masked_names, vec!["beta", "gamma"]);
    }

    #[test]
    fn chat_message_preserves_reasoning_and_opaque_state() {
        let mut msg = ChatMessage::assistant_tool_calls(
            "thinking done",
            vec![ToolCallSpec {
                call_id: ToolCallId::from_string("c1"),
                name: "read".to_owned(),
                arguments: json!({"path": "a.rs"}),
                opaque_state: Some(json!({"sig": "xyz"})),
            }],
        );
        msg.reasoning_content = Some("step-by-step".to_owned());
        msg.opaque_state = Some(json!({"thoughtSignature": "abc123"}));

        let encoded = serde_json::to_string(&msg).unwrap();
        let decoded: ChatMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, msg);

        let tr = ChatMessage::tool_result(ToolCallId::from_string("c1"), "read", "ok");
        let tr_json = serde_json::to_string(&tr).unwrap();
        let tr_decoded: ChatMessage = serde_json::from_str(&tr_json).unwrap();
        assert_eq!(tr_decoded.tool_name.as_deref(), Some("read"));
    }

    struct DummyLlmProvider;

    #[async_trait]
    impl LlmProvider for DummyLlmProvider {
        fn provider_id(&self) -> &str {
            "dummy"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            Ok(LlmResponse {
                model: request.model,
                content: "hello stream".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    #[tokio::test]
    async fn llm_provider_default_stream_wraps_complete() {
        let provider = DummyLlmProvider;
        let req = LlmRequest {
            model: "mock".to_owned(),
            static_system_prefix: "sys".to_owned(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let mut stream = provider.stream(req).await.unwrap();
        let mut chunks = Vec::new();
        while let Some(item) = stream.recv().await {
            chunks.push(item.unwrap());
        }

        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks[0],
            LlmStreamChunk::TextDelta("hello stream".to_owned())
        );
        match &chunks[1] {
            LlmStreamChunk::Done(resp) => assert_eq!(resp.content, "hello stream"),
            other => panic!("unexpected chunk: {other:?}"),
        }
    }

    struct ReasoningAndErrorLlmProvider {
        fail: bool,
    }

    #[async_trait]
    impl LlmProvider for ReasoningAndErrorLlmProvider {
        fn provider_id(&self) -> &str {
            "reasoning-or-error"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            if self.fail {
                return Err(crate::error::CoreError::Model("upstream error".to_owned()));
            }
            Ok(LlmResponse {
                model: request.model,
                content: "final answer".to_owned(),
                reasoning_content: Some("thinking...".to_owned()),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    #[tokio::test]
    async fn llm_provider_default_stream_handles_early_receiver_drop() {
        let req = LlmRequest {
            model: "mock".to_owned(),
            static_system_prefix: "sys".to_owned(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let ok_provider = ReasoningAndErrorLlmProvider { fail: false };
        // Drop immediately before reading any chunk
        let stream_immediate = ok_provider.stream(req.clone()).await.unwrap();
        drop(stream_immediate);

        // Read first chunk (ReasoningDelta), then drop before TextDelta/Done
        let mut stream_partial = ok_provider.stream(req.clone()).await.unwrap();
        let first = stream_partial.recv().await.unwrap().unwrap();
        assert_eq!(first, LlmStreamChunk::ReasoningDelta("thinking...".to_owned()));
        drop(stream_partial);

        // Error path: verify Err is forwarded when read, and drop before reading does not panic
        let err_provider = ReasoningAndErrorLlmProvider { fail: true };
        let mut err_stream = err_provider.stream(req.clone()).await.unwrap();
        let item = err_stream.recv().await.unwrap();
        assert!(matches!(item, Err(crate::error::CoreError::Model(_))));
        assert!(err_stream.recv().await.is_none());

        let err_drop = err_provider.stream(req).await.unwrap();
        drop(err_drop);
        tokio::task::yield_now().await;
    }
}
