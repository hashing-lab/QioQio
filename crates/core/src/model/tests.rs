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
