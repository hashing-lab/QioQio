//! Web Site Adapter abstraction, PoW/anti-bot honesty boundary, and protocol extraction.

pub mod deepseek_web;
pub mod known_sites;

use http::HeaderMap;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterCapabilityLevel {
    ProtocolEnhanced,
    PassiveObserved,
}

#[derive(Debug, Clone, Default)]
pub struct ChallengeDetection {
    pub blocked: bool,
    pub reason: Option<String>,
}

pub trait SiteAdapter: Send + Sync {
    fn id(&self) -> &'static str;

    fn capability_level(&self) -> AdapterCapabilityLevel;

    fn matches(&self, host: &str, path: &str) -> bool;

    /// 检测是否存在 PoW (`x-ds-pow-response`) / CAPTCHA / 风控挑战：若存在必须诚实退避为透传。
    fn detect_pow_or_challenge(
        &self,
        _headers: &HeaderMap,
        _body: &[u8],
        _response_status: Option<u16>,
    ) -> ChallengeDetection {
        ChallengeDetection::default()
    }

    /// 向非 PoW 请求 JSON 注入 compact capability preamble。
    fn inject_preamble(&self, body_bytes: &[u8], preamble: &str) -> Option<Vec<u8>>;

    /// 将工具执行结果及动态撤销通告追加到下一轮请求 JSON 中。
    fn append_tool_result_turn(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
    ) -> Option<Vec<u8>>;

    /// 从非流式响应 JSON 中提取助手文本。
    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String>;

    /// 从单帧 SSE JSON (`data:` 后内容) 提取增量文本。
    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String>;

    /// 从原始 JSON 响应里剥除协议块并写回干净文本。
    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>>;
}

#[must_use]
pub fn match_site_adapter(host: &str, path: &str) -> Option<Box<dyn SiteAdapter>> {
    let candidates: Vec<Box<dyn SiteAdapter>> = vec![
        Box::new(deepseek_web::DeepSeekWebAdapter),
        Box::new(known_sites::OpenAiCompatAdapter),
        Box::new(known_sites::DoubaoWebPassiveAdapter),
        Box::new(known_sites::ChatGptWebPassiveAdapter),
        Box::new(known_sites::ClaudeWebPassiveAdapter),
        Box::new(known_sites::GeminiWebPassiveAdapter),
    ];
    candidates.into_iter().find(|a| a.matches(host, path))
}

#[must_use]
pub fn supports_protocol_enhancement(host: &str, path: &str) -> bool {
    match_site_adapter(host, path)
        .is_some_and(|a| a.capability_level() == AdapterCapabilityLevel::ProtocolEnhanced)
}

#[must_use]
pub fn inject_openai_style_preamble(body_bytes: &[u8], preamble: &str) -> Option<Vec<u8>> {
    let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
    let obj = root.as_object_mut()?;
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        if let Some(first) = messages.first_mut().and_then(Value::as_object_mut)
            && first.get("role").and_then(Value::as_str) == Some("system")
            && let Some(content) = first.get("content").and_then(Value::as_str)
        {
            let combined = format!("{preamble}\n\n{content}");
            first.insert("content".into(), Value::String(combined));
        } else {
            messages.insert(
                0,
                serde_json::json!({
                    "role": "system",
                    "content": preamble,
                }),
            );
        }
        return serde_json::to_vec(&root).ok();
    }
    if let Some(prompt) = obj.get("prompt").and_then(Value::as_str) {
        let combined = format!("{preamble}\n\n{prompt}");
        obj.insert("prompt".into(), Value::String(combined));
        return serde_json::to_vec(&root).ok();
    }
    None
}

#[must_use]
pub fn append_openai_style_tool_turn(
    body_bytes: &[u8],
    assistant_excerpt: &str,
    tool_result_text: &str,
) -> Option<Vec<u8>> {
    let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
    let obj = root.as_object_mut()?;
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": assistant_excerpt,
        }));
        messages.push(serde_json::json!({
            "role": "user",
            "content": tool_result_text,
        }));
        return serde_json::to_vec(&root).ok();
    }
    if let Some(prompt) = obj.get("prompt").and_then(Value::as_str) {
        let combined = format!("{prompt}\n\nAssistant:\n{assistant_excerpt}\n\n{tool_result_text}");
        obj.insert("prompt".into(), Value::String(combined));
        return serde_json::to_vec(&root).ok();
    }
    None
}
