//! Web Site Adapter abstraction, PoW/anti-bot honesty boundary, and protocol extraction.

pub mod custom_json;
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

/// 跨轮次、跨 SSE chunk 的站点会话协议状态（如 DeepSeek parent/response message id 与 thinking 状态）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiteSessionState {
    pub native_web: bool,
    pub parent_message_id: Option<Value>,
    pub response_message_id: Option<Value>,
    pub in_thinking: bool,
    pub model: Option<String>,
}

/// 单帧 SSE 解析分类：严格区分可进 Tool Parser 的文本增量与应原样透传的 thinking / 元数据帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteSseFrame {
    ContentDelta(String),
    PassthroughRaw,
    Done,
}

pub trait SiteAdapter: Send + Sync {
    fn id(&self) -> &'static str;

    fn adapter_key(&self) -> String {
        self.id().to_string()
    }

    fn capability_level(&self) -> AdapterCapabilityLevel;

    fn matches(&self, host: &str, path: &str) -> bool;

    /// 从首轮请求路径与请求体初始化站点会话状态。
    fn initial_session_state(&self, _path: &str, _req_body: &[u8]) -> SiteSessionState {
        SiteSessionState::default()
    }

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

    /// 状态感知的多轮请求续写（默认委托无状态版本；DeepSeek Web 等需要 `parent_message_id` 链可覆写）。
    fn append_tool_result_turn_with_state(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
        _state: &SiteSessionState,
    ) -> Option<Vec<u8>> {
        self.append_tool_result_turn(body_bytes, assistant_excerpt, tool_result_text)
    }

    /// 从非流式响应 JSON 中提取助手文本。
    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String>;

    /// 从单帧 SSE JSON (`data:` 后内容) 提取增量文本。
    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String>;

    /// 有状态地分类与提取单帧 SSE 事件（区分 Content / Thinking / Done）。
    fn parse_sse_frame(
        &self,
        _event_name: Option<&str>,
        data_json: &str,
        _state: &mut SiteSessionState,
    ) -> SiteSseFrame {
        if data_json.trim() == "[DONE]" {
            return SiteSseFrame::Done;
        }
        if let Some(delta) = self.extract_sse_delta_text(data_json) {
            if delta.is_empty() {
                SiteSseFrame::PassthroughRaw
            } else {
                SiteSseFrame::ContentDelta(delta)
            }
        } else {
            SiteSseFrame::PassthroughRaw
        }
    }

    /// 以该站点原生 SSE 文本帧格式编码纯净增量文本。
    fn encode_sse_text_frame(&self, text: &str, _state: &SiteSessionState) -> Vec<u8> {
        let chunk = serde_json::json!({
            "id": "chatcmpl-qioqio",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": { "content": text }
            }]
        });
        format!("data: {chunk}\n\n").into_bytes()
    }

    /// 以该站点原生 SSE 错误帧格式编码异常通知（绝不伪装为正常 `[DONE]`）。
    fn encode_sse_error_frame(&self, err_msg: &str, _state: &SiteSessionState) -> Vec<u8> {
        let chunk = serde_json::json!({
            "error": {
                "message": err_msg,
                "type": "qioqio_tool_loop_error"
            }
        });
        format!("data: {chunk}\n\n").into_bytes()
    }

    /// 以该站点原生 SSE 结束帧编码终止标记。
    fn encode_sse_done_frame(&self, _state: &SiteSessionState) -> Vec<u8> {
        b"data: [DONE]\n\n".to_vec()
    }

    /// 从原始 JSON 响应里剥除协议块并写回干净文本。
    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>>;
}

#[must_use]
pub fn match_site_adapter(host: &str, path: &str) -> Option<Box<dyn SiteAdapter>> {
    let candidates: Vec<Box<dyn SiteAdapter>> = vec![
        Box::new(deepseek_web::DeepSeekWebAdapter),
        Box::new(known_sites::AnthropicMessagesAdapter),
        Box::new(known_sites::OpenAiCompatAdapter),
        Box::new(known_sites::DoubaoWebPassiveAdapter),
        Box::new(known_sites::ChatGptWebPassiveAdapter),
        Box::new(known_sites::ClaudeWebPassiveAdapter),
        Box::new(known_sites::GeminiWebPassiveAdapter),
    ];
    candidates.into_iter().find(|a| a.matches(host, path))
}

#[must_use]
pub fn match_site_adapter_by_id(id: &str) -> Option<Box<dyn SiteAdapter>> {
    match id {
        "deepseek_web" => Some(Box::new(deepseek_web::DeepSeekWebAdapter)),
        "anthropic_messages" => Some(Box::new(known_sites::AnthropicMessagesAdapter)),
        "openai_compat" => Some(Box::new(known_sites::OpenAiCompatAdapter)),
        "doubao_web" => Some(Box::new(known_sites::DoubaoWebPassiveAdapter)),
        "chatgpt_web" => Some(Box::new(known_sites::ChatGptWebPassiveAdapter)),
        "claude_web" => Some(Box::new(known_sites::ClaudeWebPassiveAdapter)),
        "gemini_web" => Some(Box::new(known_sites::GeminiWebPassiveAdapter)),
        _ => None,
    }
}

#[must_use]
pub fn supports_protocol_enhancement(host: &str, path: &str) -> bool {
    match_site_adapter(host, path)
        .is_some_and(|a| a.capability_level() == AdapterCapabilityLevel::ProtocolEnhanced)
}

#[must_use]
pub fn match_site_adapter_with_custom(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    websocket: bool,
    custom: Option<&qioqio_policy::CustomProtocolRegistry>,
) -> Option<Box<dyn SiteAdapter>> {
    if let Some(builtin) = match_site_adapter(host, path) {
        return Some(builtin);
    }
    let reg = custom?;
    reg.match_operation(host, port, method, path, websocket)
        .map(|m| {
            Box::new(custom_json::CustomJsonSiteAdapter::from_match(m)) as Box<dyn SiteAdapter>
        })
}

#[must_use]
pub fn match_site_adapter_by_key(
    adapter_key: &str,
    custom: Option<&qioqio_policy::CustomProtocolRegistry>,
) -> Option<Box<dyn SiteAdapter>> {
    if let Some(builtin) = match_site_adapter_by_id(adapter_key) {
        return Some(builtin);
    }
    let reg = custom?;
    reg.find_by_adapter_key(adapter_key).map(|m| {
        Box::new(custom_json::CustomJsonSiteAdapter::from_match(m)) as Box<dyn SiteAdapter>
    })
}

#[must_use]
pub fn supports_protocol_enhancement_with_custom(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    websocket: bool,
    custom: Option<&qioqio_policy::CustomProtocolRegistry>,
) -> bool {
    match_site_adapter_with_custom(host, port, method, path, websocket, custom)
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
