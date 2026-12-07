//! LLM 协议适配器：Anthropic Messages / OpenAI Chat Completions /
//! OpenAI Responses / Google Gemini（OpenAI-compatible 走 openai_chat codec）。
//!
//! 职责边界（保持内容与时序中立）：
//! - 请求侧：提取/改写 `model` 字段（Gemini 模型位于 URL `/models/<model>:...` 路径中；
//!   其余字段原样保留）；
//! - 响应侧：从 JSON 或 SSE 事件流中解析 usage **计数**（绝不缓存/改写
//!   正文；解析失败只影响 usage 记录，不影响转发）。
//!
//! 未知适配器仍显式报错——绝不伪装成 OpenAI-compatible（`adapter_kind_for` 返回
//! None + [`LlmError`]）。

use qioqio_contract::{Usage, UsageQuality};

use crate::sse::SseEvent;

/// 支持的协议适配器（endpoint adapter 名 → codec）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    /// `anthropic_messages`（`/v1/messages`）。
    AnthropicMessages,
    /// `openai_chat` 与 `openai_compat`（`/v1/chat/completions`）。
    OpenAiChat,
    /// `openai_responses`（`/v1/responses`、Codex `/backend-api/codex/responses`）。
    OpenAiResponses,
    /// `gemini`（`/v1beta/models/*:generateContent` 等）。
    Gemini,
}

/// LLM 网关层错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LlmError {
    /// 未实现的适配器：显式报错，绝不降级成 OpenAI-compatible 处理。
    #[error(
        "adapter '{0}' is recognized but has no gateway adapter implementation; refusing to treat it as OpenAI-compatible"
    )]
    UnsupportedAdapter(String),
}

/// endpoint adapter 名 → codec；未注册 → None。
#[must_use]
pub fn adapter_kind_for(adapter: &str) -> Option<AdapterKind> {
    match adapter {
        "anthropic_messages" => Some(AdapterKind::AnthropicMessages),
        "openai_chat" | "openai_compat" => Some(AdapterKind::OpenAiChat),
        "openai_responses" => Some(AdapterKind::OpenAiResponses),
        "gemini" => Some(AdapterKind::Gemini),
        _ => None,
    }
}

/// 显式版本：未实现的适配器返回 [`LlmError::UnsupportedAdapter`]。
///
/// # Errors
/// 适配器没有网关实现。
pub fn adapter_kind_or_error(adapter: &str) -> Result<AdapterKind, LlmError> {
    adapter_kind_for(adapter).ok_or_else(|| LlmError::UnsupportedAdapter(adapter.to_string()))
}

/// 从 Gemini URL 路径（如 `/v1beta/models/gemini-2.0-flash:generateContent`）提取模型名。
#[must_use]
pub fn extract_gemini_path_model(path: &str) -> Option<String> {
    let (_, after_models) = path.split_once("/models/")?;
    let segment = after_models
        .split([':', '/', '?'])
        .next()
        .map(str::trim)?;
    (!segment.is_empty()).then(|| segment.to_string())
}

/// 改写 Gemini URL 路径中的模型名，保留前缀与操作后缀（如 `:generateContent` / `:streamGenerateContent`）。
#[must_use]
pub fn rewrite_gemini_path_model(path: &str, new_model: &str) -> Option<String> {
    let trimmed_model = new_model.trim();
    if trimmed_model.is_empty() {
        return None;
    }
    let idx = path.find("/models/")?;
    let prefix_end = idx + "/models/".len();
    let rest = &path[prefix_end..];
    let end_rel = rest
        .find([':', '/', '?'])
        .unwrap_or(rest.len());
    if rest[..end_rel].trim().is_empty() {
        return None;
    }
    let suffix = &rest[end_rel..];
    Some(format!("{}{}{}", &path[..prefix_end], trimmed_model, suffix))
}

impl AdapterKind {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic_messages",
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::Gemini => "gemini",
        }
    }

    /// 请求体中的 `model` 字段（Gemini 模型在 URL 路径中，请求体通常无该字段）。
    #[must_use]
    pub fn extract_request_model(&self, body: &serde_json::Value) -> Option<String> {
        body.get("model")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// route 改写：仅替换请求体 `model` 字段（Gemini 模型在 URL 路径中，绝不注入非法体字段）。
    /// 非 object body 或 Gemini → false。
    pub fn rewrite_model(&self, body: &mut serde_json::Value, model: &str) -> bool {
        if matches!(self, Self::Gemini) {
            return false;
        }
        if let Some(object) = body.as_object_mut() {
            object.insert(
                "model".to_string(),
                serde_json::Value::String(model.to_string()),
            );
            true
        } else {
            false
        }
    }

    /// 请求是否要求流式响应（OpenAI/Anthropic 为 `stream: true`；Gemini 通常走 `:streamGenerateContent`）。
    #[must_use]
    pub fn is_stream_request(&self, body: &serde_json::Value) -> bool {
        body.get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// 非流式 JSON 响应的 usage 解析（真实 upstream 计数）。
    #[must_use]
    pub fn parse_usage_json(&self, body: &serde_json::Value) -> Option<Usage> {
        let mut acc = UsageAccumulator::new();
        match self {
            Self::AnthropicMessages => {
                let usage = body.get("usage")?;
                acc.absorb_anthropic_usage(usage);
            }
            Self::OpenAiChat => {
                let usage = body.get("usage")?;
                acc.absorb_openai_usage(usage);
            }
            Self::OpenAiResponses => {
                let usage = body.get("usage")?;
                acc.absorb_openai_usage(usage);
            }
            Self::Gemini => {
                let usage = body.get("usageMetadata")?;
                acc.absorb_gemini_usage(usage);
            }
        }
        acc.finish(UsageQuality::Upstream)
    }

    /// SSE 事件吸收（按事件类型增量更新 accumulator；事件内容原样转发）。
    pub fn absorb_sse_event(&self, event: &SseEvent, acc: &mut UsageAccumulator) {
        let Some(json) = event.data_json() else {
            return;
        };
        match self {
            Self::AnthropicMessages => match json.get("type").and_then(|v| v.as_str()) {
                Some("message_start") => {
                    if let Some(usage) =
                        json.get("message").and_then(|message| message.get("usage"))
                    {
                        acc.absorb_anthropic_usage(usage);
                    }
                }
                // message_delta 的 usage.output_tokens 是累计值：覆盖而非累加。
                Some("message_delta") => {
                    if let Some(usage) = json.get("usage")
                        && let Some(out) = get_u64(usage, &["output_tokens"])
                    {
                        acc.tokens_out = Some(out);
                    }
                }
                _ => {}
            },
            Self::OpenAiChat => {
                // 任何 chunk 携带非 null usage → 覆盖（通常是末 chunk）。
                if let Some(usage) = json.get("usage").filter(|u| !u.is_null()) {
                    acc.absorb_openai_usage(usage);
                }
            }
            Self::OpenAiResponses => {
                if json.get("type").and_then(|v| v.as_str()) == Some("response.completed")
                    && let Some(usage) = json
                        .get("response")
                        .and_then(|response| response.get("usage"))
                {
                    acc.absorb_openai_usage(usage);
                }
            }
            Self::Gemini => {
                if let Some(usage) = json.get("usageMetadata").filter(|u| !u.is_null()) {
                    acc.absorb_gemini_usage(usage);
                }
            }
        }
    }
}

/// 跨 SSE 事件的 usage 累加器（ Anthropic：start 进 / delta 出；
/// OpenAI：整块覆盖）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsageAccumulator {
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    pub cached: Option<u64>,
}

impl UsageAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Anthropic usage 形状（message_start / JSON 响应共用）：
    /// `{input_tokens, output_tokens, cache_creation_input_tokens,
    ///  cache_read_input_tokens}`。cache 计入 tokens_in 与 cached（读）。
    pub fn absorb_anthropic_usage(&mut self, usage: &serde_json::Value) {
        let input = get_u64(usage, &["input_tokens"]).unwrap_or(0);
        let cache_creation = get_u64(usage, &["cache_creation_input_tokens"]).unwrap_or(0);
        if usage.get("input_tokens").is_some() {
            self.tokens_in = Some(input.saturating_add(cache_creation));
        }
        if let Some(cache_read) = get_u64(usage, &["cache_read_input_tokens"]) {
            self.cached = Some(cache_read);
        }
        if let Some(out) = get_u64(usage, &["output_tokens"]) {
            self.tokens_out = Some(out);
        }
    }

    /// OpenAI usage 形状（chat / responses 共用）：
    /// `{prompt_tokens|input_tokens, completion_tokens|output_tokens,
    ///  total_tokens, prompt_tokens_details.cached_tokens|
    ///  input_tokens_details.cached_tokens}`。
    pub fn absorb_openai_usage(&mut self, usage: &serde_json::Value) {
        if let Some(input) = get_u64(usage, &["prompt_tokens", "input_tokens"]) {
            self.tokens_in = Some(input);
        }
        if let Some(out) = get_u64(usage, &["completion_tokens", "output_tokens"]) {
            self.tokens_out = Some(out);
        }
        let cached = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(serde_json::Value::as_u64)
            .or_else(|| {
                usage
                    .get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(serde_json::Value::as_u64)
            });
        if let Some(cached) = cached {
            self.cached = Some(cached);
        }
    }

    /// Gemini `usageMetadata` 形状：
    /// `{promptTokenCount, candidatesTokenCount, thoughtsTokenCount, cachedContentTokenCount, totalTokenCount}`。
    pub fn absorb_gemini_usage(&mut self, usage: &serde_json::Value) {
        if let Some(prompt) = get_u64(usage, &["promptTokenCount"]) {
            self.tokens_in = Some(prompt);
        }
        if let Some(candidates) = get_u64(usage, &["candidatesTokenCount"]) {
            let thoughts = get_u64(usage, &["thoughtsTokenCount"]).unwrap_or(0);
            self.tokens_out = Some(candidates.saturating_add(thoughts));
        } else if let (Some(total), Some(prompt)) = (
            get_u64(usage, &["totalTokenCount"]),
            get_u64(usage, &["promptTokenCount"]),
        ) {
            self.tokens_out = Some(total.saturating_sub(prompt));
        }
        if let Some(cached) = get_u64(usage, &["cachedContentTokenCount"]) {
            self.cached = Some(cached);
        }
    }

    /// 产出口径：`quality=upstream`（数字来自真实上游解析；没有解析到任何
    /// 计数 → None，绝不编造）。
    #[must_use]
    pub fn finish(self, quality: UsageQuality) -> Option<Usage> {
        if self.tokens_in.is_none() && self.tokens_out.is_none() {
            return None;
        }
        Some(Usage {
            tokens_in: self.tokens_in.unwrap_or(0),
            tokens_out: self.tokens_out.unwrap_or(0),
            cached: self.cached.unwrap_or(0),
            quality,
            method: None,
        })
    }
}

/// 按候选键名取第一个非负整数字段。
fn get_u64(value: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(serde_json::Value::as_u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_registry_maps_names_and_rejects_unsupported() {
        assert_eq!(
            adapter_kind_for("anthropic_messages"),
            Some(AdapterKind::AnthropicMessages)
        );
        assert_eq!(
            adapter_kind_for("openai_chat"),
            Some(AdapterKind::OpenAiChat)
        );
        assert_eq!(
            adapter_kind_for("openai_compat"),
            Some(AdapterKind::OpenAiChat),
            "OpenAI-compatible 与 chat 共用 codec"
        );
        assert_eq!(
            adapter_kind_for("openai_responses"),
            Some(AdapterKind::OpenAiResponses)
        );
        assert_eq!(adapter_kind_for("gemini"), Some(AdapterKind::Gemini));
        // 未实现适配器：None + 显式错误（绝不伪装 OpenAI-compatible）。
        assert_eq!(adapter_kind_for("unknown_vendor"), None);
        let err = adapter_kind_or_error("unknown_vendor").unwrap_err();
        assert!(matches!(err, LlmError::UnsupportedAdapter(ref name) if name == "unknown_vendor"));
        let message = err.to_string();
        assert!(message.contains("unknown_vendor"), "{message}");
        assert!(
            message.contains("no gateway adapter"),
            "error must state the adapter is unimplemented: {message}"
        );
        assert!(
            !message
                .to_lowercase()
                .contains("openai-compatible fallback")
        );
        assert!(adapter_kind_for("not_a_real_adapter").is_none());
    }

    #[test]
    fn gemini_path_model_extract_and_rewrite_and_usage() {
        assert_eq!(
            extract_gemini_path_model("/v1beta/models/gemini-2.0-flash:generateContent").as_deref(),
            Some("gemini-2.0-flash")
        );
        assert_eq!(
            extract_gemini_path_model("/v1/models/gemini-2.5-pro:streamGenerateContent?alt=sse")
                .as_deref(),
            Some("gemini-2.5-pro")
        );
        assert_eq!(
            rewrite_gemini_path_model(
                "/v1beta/models/gemini-2.0-flash:streamGenerateContent",
                "gemini-2.5-pro"
            )
            .as_deref(),
            Some("/v1beta/models/gemini-2.5-pro:streamGenerateContent")
        );
        let mut body = serde_json::json!({"contents":[{"parts":[{"text":"hi"}]}]});
        assert!(!AdapterKind::Gemini.rewrite_model(&mut body, "gemini-2.5-pro"));
        assert!(body.get("model").is_none());

        let resp = serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "hello"}]}}],
            "usageMetadata": {
                "promptTokenCount": 18,
                "candidatesTokenCount": 9,
                "thoughtsTokenCount": 4,
                "cachedContentTokenCount": 3,
                "totalTokenCount": 31
            }
        });
        let usage = AdapterKind::Gemini
            .parse_usage_json(&resp)
            .expect("gemini usage");
        assert_eq!((usage.tokens_in, usage.tokens_out, usage.cached), (18, 13, 3));

        let mut acc = UsageAccumulator::new();
        let sse = SseEvent {
            event: None,
            data: serde_json::json!({
                "candidates": [{"content": {"parts": [{"text": "ok"}]}}],
                "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 6}
            })
            .to_string(),
            id: None,
        };
        AdapterKind::Gemini.absorb_sse_event(&sse, &mut acc);
        let streamed = acc.finish(UsageQuality::Upstream).expect("streamed usage");
        assert_eq!((streamed.tokens_in, streamed.tokens_out), (10, 6));
    }

    #[test]
    fn anthropic_model_extract_and_rewrite_preserves_shape() {
        let kind = AdapterKind::AnthropicMessages;
        let mut body: serde_json::Value = serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        });
        assert_eq!(
            kind.extract_request_model(&body).as_deref(),
            Some("claude-sonnet-4")
        );
        assert!(kind.is_stream_request(&body));
        assert!(kind.rewrite_model(&mut body, "mock-strong"));
        assert_eq!(body["model"], "mock-strong");
        // 其余字段原样保留。
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["messages"][0]["content"], "hi");
        assert!(body.as_object().unwrap().contains_key("stream"));
    }

    #[test]
    fn openai_extract_and_rewrite() {
        for kind in [AdapterKind::OpenAiChat, AdapterKind::OpenAiResponses] {
            let mut body = serde_json::json!({"model": "gpt-5", "input": [], "stream": false});
            assert_eq!(kind.extract_request_model(&body).as_deref(), Some("gpt-5"));
            assert!(!kind.is_stream_request(&body));
            assert!(kind.rewrite_model(&mut body, "mock-fast"));
            assert_eq!(body["model"], "mock-fast");
            assert_eq!(body["input"], serde_json::json!([]));
        }
    }

    #[test]
    fn rewrite_non_object_fails_safely() {
        let mut body = serde_json::json!("not-an-object");
        assert!(!AdapterKind::OpenAiChat.rewrite_model(&mut body, "m"));
    }

    #[test]
    fn anthropic_usage_json_parse() {
        let body = serde_json::json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "usage": {
                "input_tokens": 25,
                "output_tokens": 7,
                "cache_creation_input_tokens": 10,
                "cache_read_input_tokens": 4
            }
        });
        let usage = AdapterKind::AnthropicMessages
            .parse_usage_json(&body)
            .expect("usage parsed");
        assert_eq!(usage.tokens_in, 35, "input + cache_creation");
        assert_eq!(usage.tokens_out, 7);
        assert_eq!(usage.cached, 4, "cache read");
        assert_eq!(usage.quality, UsageQuality::Upstream);
    }

    #[test]
    fn openai_usage_json_parse_including_cached_details() {
        let body = serde_json::json!({
            "id": "chatcmpl-1",
            "choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 7,
                "total_tokens": 18,
                "prompt_tokens_details": {"cached_tokens": 3}
            }
        });
        let usage = AdapterKind::OpenAiChat
            .parse_usage_json(&body)
            .expect("usage parsed");
        assert_eq!(
            (usage.tokens_in, usage.tokens_out, usage.cached),
            (11, 7, 3)
        );
    }

    #[test]
    fn responses_usage_json_parse() {
        let body = serde_json::json!({
            "id": "resp_1",
            "object": "response",
            "usage": {
                "input_tokens": 5,
                "output_tokens": 2,
                "total_tokens": 7,
                "input_tokens_details": {"cached_tokens": 1}
            }
        });
        let usage = AdapterKind::OpenAiResponses
            .parse_usage_json(&body)
            .expect("usage parsed");
        assert_eq!((usage.tokens_in, usage.tokens_out, usage.cached), (5, 2, 1));
    }

    #[test]
    fn anthropic_sse_sequence_absorbs_start_and_delta() {
        let kind = AdapterKind::AnthropicMessages;
        let mut acc = UsageAccumulator::new();
        let start = SseEvent {
            event: None,
            data: serde_json::json!({
                "type": "message_start",
                "message": {"usage": {
                    "input_tokens": 25,
                    "output_tokens": 1,
                    "cache_creation_input_tokens": 10,
                    "cache_read_input_tokens": 4
                }}
            })
            .to_string(),
            id: None,
        };
        kind.absorb_sse_event(&start, &mut acc);
        let delta = SseEvent {
            event: None,
            data: serde_json::json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 17}
            })
            .to_string(),
            id: None,
        };
        kind.absorb_sse_event(&delta, &mut acc);
        let usage = acc.finish(UsageQuality::Upstream).expect("usage");
        assert_eq!(usage.tokens_in, 35);
        assert_eq!(usage.tokens_out, 17, "delta 是累计值：覆盖");
        assert_eq!(usage.cached, 4);
    }

    #[test]
    fn openai_chat_sse_final_chunk_usage() {
        let kind = AdapterKind::OpenAiChat;
        let mut acc = UsageAccumulator::new();
        // 前面的 chunk 不带 usage（内容 chunk 原样转发，只扫描计数）。
        let content = SseEvent {
            event: None,
            data: serde_json::json!({"id":"1","choices":[{"delta":{"content":"he"}}]}).to_string(),
            id: None,
        };
        kind.absorb_sse_event(&content, &mut acc);
        assert!(
            acc.clone().finish(UsageQuality::Upstream).is_none(),
            "无 usage 不编造"
        );
        let final_chunk = SseEvent {
            event: None,
            data: serde_json::json!({
                "id":"1","choices":[],
                "usage": {"prompt_tokens": 9, "completion_tokens": 4, "total_tokens": 13}
            })
            .to_string(),
            id: None,
        };
        kind.absorb_sse_event(&final_chunk, &mut acc);
        let usage = acc.finish(UsageQuality::Upstream).expect("usage");
        assert_eq!((usage.tokens_in, usage.tokens_out), (9, 4));
    }

    #[test]
    fn responses_sse_completed_event_usage() {
        let kind = AdapterKind::OpenAiResponses;
        let mut acc = UsageAccumulator::new();
        let event = SseEvent {
            event: None,
            data: serde_json::json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_1",
                    "usage": {"input_tokens": 5, "output_tokens": 2,
                              "input_tokens_details": {"cached_tokens": 1}}
                }
            })
            .to_string(),
            id: None,
        };
        kind.absorb_sse_event(&event, &mut acc);
        let usage = acc.finish(UsageQuality::Upstream).expect("usage");
        assert_eq!((usage.tokens_in, usage.tokens_out, usage.cached), (5, 2, 1));
    }

    #[test]
    fn sse_non_json_events_ignored() {
        let kind = AdapterKind::AnthropicMessages;
        let mut acc = UsageAccumulator::new();
        let done = SseEvent {
            event: None,
            data: "[DONE]".to_string(),
            id: None,
        };
        kind.absorb_sse_event(&done, &mut acc);
        assert!(acc.finish(UsageQuality::Upstream).is_none());
    }
}
