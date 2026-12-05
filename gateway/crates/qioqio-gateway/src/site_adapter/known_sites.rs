//! Built-in OpenAI-Compatible Adapter 与首批主流 AI Web 识别 Adapter。
//!
//! 诚实区分：
//! - OpenAI-compatible 对话接口具备清晰可解析的 JSON/SSE 语义 -> `ProtocolEnhanced`；
//! - 豆包/ChatGPT/Claude/Gemini 网页端官方私有协议默认标注为 `PassiveObserved`，
//!   除非显式走兼容文本协议通道，否则绝不虚构或破坏专有加密/二进制流。

use serde_json::Value;

use super::{
    AdapterCapabilityLevel, SiteAdapter, SiteSessionState, SiteSseFrame,
    append_openai_style_tool_turn, inject_openai_style_preamble,
};

pub struct AnthropicMessagesAdapter;

impl SiteAdapter for AnthropicMessagesAdapter {
    fn id(&self) -> &'static str {
        "anthropic_messages"
    }

    fn capability_level(&self) -> AdapterCapabilityLevel {
        AdapterCapabilityLevel::ProtocolEnhanced
    }

    fn matches(&self, _host: &str, path: &str) -> bool {
        path.ends_with("/v1/messages") || path.ends_with("/messages")
    }

    fn inject_preamble(&self, body_bytes: &[u8], preamble: &str) -> Option<Vec<u8>> {
        let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
        let obj = root.as_object_mut()?;
        match obj.get_mut("system") {
            Some(Value::String(existing)) => {
                *existing = format!("{preamble}\n\n{existing}");
            }
            Some(Value::Array(blocks)) => {
                blocks.insert(
                    0,
                    serde_json::json!({
                        "type": "text",
                        "text": preamble,
                    }),
                );
            }
            _ => {
                obj.insert("system".into(), Value::String(preamble.to_string()));
            }
        }
        serde_json::to_vec(&root).ok()
    }

    fn append_tool_result_turn(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
    ) -> Option<Vec<u8>> {
        let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
        let obj = root.as_object_mut()?;
        let messages = obj.get_mut("messages").and_then(Value::as_array_mut)?;
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": assistant_excerpt,
        }));
        messages.push(serde_json::json!({
            "role": "user",
            "content": tool_result_text,
        }));
        serde_json::to_vec(&root).ok()
    }

    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String> {
        let v: Value = serde_json::from_slice(body_bytes).ok()?;
        let arr = v.get("content").and_then(Value::as_array)?;
        let mut joined = String::new();
        for block in arr {
            if block.get("type").and_then(Value::as_str) == Some("text")
                && let Some(t) = block.get("text").and_then(Value::as_str)
            {
                joined.push_str(t);
            }
        }
        (!joined.is_empty()).then_some(joined)
    }

    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String> {
        let v: Value = serde_json::from_str(data_json).ok()?;
        if v.get("type").and_then(Value::as_str) == Some("content_block_delta")
            && v.pointer("/delta/type").and_then(Value::as_str) != Some("thinking_delta")
            && let Some(s) = v
                .get("delta")
                .and_then(|d| d.get("text"))
                .and_then(Value::as_str)
        {
            return Some(s.to_string());
        }
        None
    }

    fn parse_sse_frame(
        &self,
        event_name: Option<&str>,
        data_json: &str,
        _state: &mut SiteSessionState,
    ) -> SiteSseFrame {
        if matches!(event_name, Some("message_stop")) || data_json.trim() == "[DONE]" {
            return SiteSseFrame::Done;
        }
        if let Ok(v) = serde_json::from_str::<Value>(data_json.trim()) {
            let etype = v.get("type").and_then(Value::as_str).unwrap_or("");
            if etype == "message_stop" {
                return SiteSseFrame::Done;
            }
            if etype == "content_block_delta"
                && v.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                && let Some(text) = v.pointer("/delta/text").and_then(Value::as_str)
                && !text.is_empty()
            {
                return SiteSseFrame::ContentDelta(text.to_string());
            }
        }
        SiteSseFrame::PassthroughRaw
    }

    fn encode_sse_text_frame(&self, text: &str, _state: &SiteSessionState) -> Vec<u8> {
        let payload = serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": text }
        });
        format!("event: content_block_delta\ndata: {payload}\n\n").into_bytes()
    }

    fn encode_sse_error_frame(&self, err_msg: &str, _state: &SiteSessionState) -> Vec<u8> {
        let payload = serde_json::json!({
            "type": "error",
            "error": { "type": "qioqio_tool_loop_error", "message": err_msg }
        });
        format!("event: error\ndata: {payload}\n\n").into_bytes()
    }

    fn encode_sse_done_frame(&self, _state: &SiteSessionState) -> Vec<u8> {
        b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec()
    }

    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>> {
        let mut v: Value = serde_json::from_slice(body_bytes).ok()?;
        let arr = v.get_mut("content").and_then(Value::as_array_mut)?;
        let mut updated = false;
        for block in arr.iter_mut() {
            if block.get("type").and_then(Value::as_str) == Some("text")
                && let Some(obj) = block.as_object_mut()
            {
                obj.insert("text".into(), Value::String(clean_text.to_string()));
                updated = true;
                break;
            }
        }
        if !updated {
            arr.push(serde_json::json!({ "type": "text", "text": clean_text }));
        }
        serde_json::to_vec(&v).ok()
    }
}

pub struct OpenAiCompatAdapter;

impl SiteAdapter for OpenAiCompatAdapter {
    fn id(&self) -> &'static str {
        "openai_compat"
    }

    fn capability_level(&self) -> AdapterCapabilityLevel {
        AdapterCapabilityLevel::ProtocolEnhanced
    }

    fn matches(&self, _host: &str, path: &str) -> bool {
        path.ends_with("/chat/completions")
    }

    fn inject_preamble(&self, body_bytes: &[u8], preamble: &str) -> Option<Vec<u8>> {
        inject_openai_style_preamble(body_bytes, preamble)
    }

    fn append_tool_result_turn(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
    ) -> Option<Vec<u8>> {
        append_openai_style_tool_turn(body_bytes, assistant_excerpt, tool_result_text)
    }

    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String> {
        let v: Value = serde_json::from_slice(body_bytes).ok()?;
        v.get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c0| c0.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String> {
        let v: Value = serde_json::from_str(data_json).ok()?;
        v.get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c0| c0.get("delta"))
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>> {
        let mut v: Value = serde_json::from_slice(body_bytes).ok()?;
        if let Some(msg) = v
            .get_mut("choices")
            .and_then(|c| c.get_mut(0))
            .and_then(|c0| c0.get_mut("message"))
            .and_then(Value::as_object_mut)
        {
            msg.insert("content".into(), Value::String(clean_text.to_string()));
            return serde_json::to_vec(&v).ok();
        }
        None
    }
}

macro_rules! passive_web_adapter {
    ($struct_name:ident, $id:expr, $domains:expr) => {
        pub struct $struct_name;
        impl SiteAdapter for $struct_name {
            fn id(&self) -> &'static str {
                $id
            }
            fn capability_level(&self) -> AdapterCapabilityLevel {
                AdapterCapabilityLevel::PassiveObserved
            }
            fn matches(&self, host: &str, _path: &str) -> bool {
                let h = host.trim().to_ascii_lowercase();
                $domains
                    .iter()
                    .any(|d| h == *d || h.ends_with(&format!(".{d}")))
            }
            fn inject_preamble(&self, _body_bytes: &[u8], _preamble: &str) -> Option<Vec<u8>> {
                None
            }
            fn append_tool_result_turn(
                &self,
                _body_bytes: &[u8],
                _assistant_excerpt: &str,
                _tool_result_text: &str,
            ) -> Option<Vec<u8>> {
                None
            }
            fn extract_json_assistant_text(&self, _body_bytes: &[u8]) -> Option<String> {
                None
            }
            fn extract_sse_delta_text(&self, _data_json: &str) -> Option<String> {
                None
            }
            fn rewrite_json_assistant_text(
                &self,
                _body_bytes: &[u8],
                _clean_text: &str,
            ) -> Option<Vec<u8>> {
                None
            }
        }
    };
}

passive_web_adapter!(DoubaoWebPassiveAdapter, "doubao_web", ["doubao.com"]);
passive_web_adapter!(
    ChatGptWebPassiveAdapter,
    "chatgpt_web",
    ["chatgpt.com", "chat.openai.com"]
);
passive_web_adapter!(ClaudeWebPassiveAdapter, "claude_web", ["claude.ai"]);
passive_web_adapter!(GeminiWebPassiveAdapter, "gemini_web", ["gemini.google.com"]);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_messages_adapter_injects_top_level_system_and_emits_anthropic_sse() {
        let adapter = AnthropicMessagesAdapter;
        assert!(adapter.matches("api.anthropic.com", "/v1/messages"));
        assert!(!OpenAiCompatAdapter.matches("api.anthropic.com", "/v1/messages"));

        let req = br#"{"model":"claude-3-7-sonnet","system":"You are helpful.","messages":[{"role":"user","content":"hi"}]}"#;
        let injected = adapter.inject_preamble(req, "[PREAMBLE]").unwrap();
        let val: Value = serde_json::from_slice(&injected).unwrap();
        // Top-level system is updated; messages never receives invalid {"role":"system"}
        assert!(val["system"].as_str().unwrap().starts_with("[PREAMBLE]"));
        assert_eq!(val["messages"].as_array().unwrap().len(), 1);
        assert_eq!(val["messages"][0]["role"], "user");

        // Block array system format is also preserved
        let req_blocks = br#"{"model":"claude-3-7-sonnet","system":[{"type":"text","text":"existing"}],"messages":[{"role":"user","content":"hi"}]}"#;
        let injected_blocks = adapter.inject_preamble(req_blocks, "[PREAMBLE]").unwrap();
        let val_blocks: Value = serde_json::from_slice(&injected_blocks).unwrap();
        assert_eq!(val_blocks["system"][0]["text"], "[PREAMBLE]");
        assert_eq!(val_blocks["system"][1]["text"], "existing");

        // SSE frame parser ignores thinking_delta, captures text_delta, handles message_stop
        let mut st = SiteSessionState::default();
        assert_eq!(
            adapter.parse_sse_frame(
                Some("content_block_delta"),
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hidden"}}"#,
                &mut st
            ),
            SiteSseFrame::PassthroughRaw
        );
        assert_eq!(
            adapter.parse_sse_frame(
                Some("content_block_delta"),
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"visible"}}"#,
                &mut st
            ),
            SiteSseFrame::ContentDelta("visible".into())
        );
        assert_eq!(
            adapter.parse_sse_frame(Some("message_stop"), r#"{"type":"message_stop"}"#, &mut st),
            SiteSseFrame::Done
        );

        let out_frame = String::from_utf8(adapter.encode_sse_text_frame("hello", &st)).unwrap();
        assert!(out_frame.contains("event: content_block_delta"));
        assert!(out_frame.contains(r#""text_delta""#));
        let done_frame = String::from_utf8(adapter.encode_sse_done_frame(&st)).unwrap();
        assert!(done_frame.contains("event: message_stop"));
    }
}
