//! Built-in OpenAI-Compatible Adapter 与首批主流 AI Web 识别 Adapter。
//!
//! 诚实区分：
//! - OpenAI-compatible 对话接口具备清晰可解析的 JSON/SSE 语义 -> `ProtocolEnhanced`；
//! - 豆包/ChatGPT/Claude/Gemini 网页端官方私有协议默认标注为 `PassiveObserved`，
//!   除非显式走兼容文本协议通道，否则绝不虚构或破坏专有加密/二进制流。

use serde_json::Value;

use super::{
    AdapterCapabilityLevel, SiteAdapter, append_openai_style_tool_turn,
    inject_openai_style_preamble,
};

pub struct OpenAiCompatAdapter;

impl SiteAdapter for OpenAiCompatAdapter {
    fn id(&self) -> &'static str {
        "openai_compat"
    }

    fn capability_level(&self) -> AdapterCapabilityLevel {
        AdapterCapabilityLevel::ProtocolEnhanced
    }

    fn matches(&self, _host: &str, path: &str) -> bool {
        path.ends_with("/chat/completions") || path.ends_with("/v1/messages")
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
        if let Some(s) = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c0| c0.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
        {
            return Some(s.to_string());
        }
        if let Some(arr) = v.get("content").and_then(Value::as_array) {
            let mut joined = String::new();
            for block in arr {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = block.get("text").and_then(Value::as_str)
                {
                    joined.push_str(t);
                }
            }
            if !joined.is_empty() {
                return Some(joined);
            }
        }
        None
    }

    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String> {
        let v: Value = serde_json::from_str(data_json).ok()?;
        if let Some(s) = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c0| c0.get("delta"))
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
        {
            return Some(s.to_string());
        }
        if v.get("type").and_then(Value::as_str) == Some("content_block_delta")
            && let Some(s) = v
                .get("delta")
                .and_then(|d| d.get("text"))
                .and_then(Value::as_str)
        {
            return Some(s.to_string());
        }
        None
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
