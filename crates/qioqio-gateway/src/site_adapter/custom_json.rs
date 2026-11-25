//! 基于 JSON 规则驱动的自定义 Web / LLM SiteAdapter。
//!
//! 根据 `CustomProtocolSpec` + 命中的 `CustomProtocolOperation` 动态执行：
//! - `chat_send` / `chat_edit` / `chat_regenerate`：若 `capability_enhance = true`，按
//!   `requestMapping` 与 `responseMapping`（RFC 6901 JSON Pointer）执行能力增强与流解析；
//! - `file_upload` / `file_download` / `auth_challenge` / 未知风控挑战：严格返回
//!   `PassiveObserved` 并在检测到挑战头/状态码时立刻透传，绝不缓冲修改二进制大文件或伪造认证。

use http::HeaderMap;
use qioqio_policy::{
    CustomOperationKind, CustomPreambleMode, CustomProtocolMatch, CustomProtocolOperation,
    CustomProtocolSpec, CustomStreamingMode,
};
use serde_json::Value;

use super::{
    AdapterCapabilityLevel, ChallengeDetection, SiteAdapter, SiteSessionState, SiteSseFrame,
    append_openai_style_tool_turn, inject_openai_style_preamble,
};

pub struct CustomJsonSiteAdapter {
    pub spec: CustomProtocolSpec,
    pub operation: CustomProtocolOperation,
}

impl CustomJsonSiteAdapter {
    #[must_use]
    pub fn from_match(matched: CustomProtocolMatch) -> Self {
        Self {
            spec: matched.spec,
            operation: matched.operation,
        }
    }

    fn is_enhanced_kind(&self) -> bool {
        self.operation.capability_enhance
            && matches!(
                self.operation.kind,
                CustomOperationKind::ChatSend
                    | CustomOperationKind::ChatEdit
                    | CustomOperationKind::ChatRegenerate
            )
            && !matches!(
                self.operation.streaming,
                CustomStreamingMode::Binary | CustomStreamingMode::None
            )
    }

    fn inject_by_pointer(root: &mut Value, pointer: &str, preamble: &str) -> bool {
        let Some(target) = root.pointer_mut(pointer) else {
            return false;
        };
        match target {
            Value::String(existing) => {
                *existing = if existing.trim().is_empty() {
                    preamble.to_string()
                } else {
                    format!("{preamble}\n\n{existing}")
                };
                true
            }
            Value::Array(arr) => {
                let is_messages = pointer.contains("messages");
                if is_messages {
                    if let Some(first) = arr.first_mut().and_then(Value::as_object_mut)
                        && first.get("role").and_then(Value::as_str) == Some("system")
                        && let Some(content) = first.get("content").and_then(Value::as_str)
                    {
                        first.insert(
                            "content".into(),
                            Value::String(format!("{preamble}\n\n{content}")),
                        );
                    } else {
                        arr.insert(
                            0,
                            serde_json::json!({
                                "role": "system",
                                "content": preamble,
                            }),
                        );
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn extract_first_string(val: &Value, pointers: &[String]) -> Option<String> {
        for ptr in pointers {
            if let Some(s) = val.pointer(ptr).and_then(Value::as_str)
                && !s.is_empty()
            {
                return Some(s.to_string());
            }
        }
        None
    }
}

impl SiteAdapter for CustomJsonSiteAdapter {
    fn id(&self) -> &'static str {
        "custom_web"
    }

    fn adapter_key(&self) -> String {
        format!("custom_protocol:{}:{}", self.spec.id, self.operation.id)
    }

    fn capability_level(&self) -> AdapterCapabilityLevel {
        if self.is_enhanced_kind() {
            AdapterCapabilityLevel::ProtocolEnhanced
        } else {
            AdapterCapabilityLevel::PassiveObserved
        }
    }

    fn matches(&self, host: &str, path: &str) -> bool {
        self.spec
            .match_operation(
                host,
                self.spec.ports.first().copied().unwrap_or(443),
                self.operation
                    .methods
                    .first()
                    .map_or("POST", String::as_str),
                path,
                false,
            )
            .is_some()
    }

    fn initial_session_state(&self, _path: &str, req_body: &[u8]) -> SiteSessionState {
        let parsed = serde_json::from_slice::<Value>(req_body).ok();
        let parent_message_id = parsed.as_ref().and_then(|v| {
            self.operation
                .request_mapping
                .parent_message_id_path
                .as_deref()
                .and_then(|ptr| v.pointer(ptr))
                .or_else(|| v.get("parent_message_id"))
                .filter(|p| !p.is_null())
                .cloned()
        });
        let model = parsed.as_ref().and_then(|v| {
            self.operation
                .request_mapping
                .model_path
                .as_deref()
                .and_then(|ptr| v.pointer(ptr))
                .or_else(|| v.get("model"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let native_web = self
            .operation
            .request_mapping
            .prompt_path
            .as_deref()
            .is_some_and(|p| p != "/messages");
        SiteSessionState {
            native_web,
            parent_message_id,
            response_message_id: None,
            in_thinking: false,
            model,
        }
    }

    fn detect_pow_or_challenge(
        &self,
        headers: &HeaderMap,
        _body: &[u8],
        response_status: Option<u16>,
    ) -> ChallengeDetection {
        for (name, _) in headers {
            let lower = name.as_str().to_ascii_lowercase();
            if self
                .spec
                .safety
                .passthrough_challenge_headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&lower))
            {
                return ChallengeDetection {
                    blocked: true,
                    reason: Some(format!("custom_protocol_challenge_header:{lower}")),
                };
            }
        }
        if let Some(status) = response_status
            && self
                .spec
                .safety
                .passthrough_challenge_statuses
                .contains(&status)
        {
            return ChallengeDetection {
                blocked: true,
                reason: Some(format!("custom_protocol_challenge_status:{status}")),
            };
        }
        ChallengeDetection::default()
    }

    fn inject_preamble(&self, body_bytes: &[u8], preamble: &str) -> Option<Vec<u8>> {
        if !self.is_enhanced_kind()
            || self.operation.request_mapping.preamble_mode == CustomPreambleMode::None
        {
            return None;
        }
        let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
        let mode = self.operation.request_mapping.preamble_mode;
        if mode == CustomPreambleMode::PrependPrompt
            && let Some(ptr) = self.operation.request_mapping.prompt_path.as_deref()
            && Self::inject_by_pointer(&mut root, ptr, preamble)
        {
            return serde_json::to_vec(&root).ok();
        }
        if let Some(ptr) = self.operation.request_mapping.messages_path.as_deref()
            && Self::inject_by_pointer(&mut root, ptr, preamble)
        {
            return serde_json::to_vec(&root).ok();
        }
        if let Some(ptr) = self.operation.request_mapping.prompt_path.as_deref()
            && Self::inject_by_pointer(&mut root, ptr, preamble)
        {
            return serde_json::to_vec(&root).ok();
        }
        inject_openai_style_preamble(body_bytes, preamble)
    }

    fn append_tool_result_turn(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
    ) -> Option<Vec<u8>> {
        self.append_tool_result_turn_with_state(
            body_bytes,
            assistant_excerpt,
            tool_result_text,
            &SiteSessionState::default(),
        )
    }

    fn append_tool_result_turn_with_state(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
        state: &SiteSessionState,
    ) -> Option<Vec<u8>> {
        let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
        if let Some(msg_ptr) = self.operation.request_mapping.messages_path.as_deref()
            && let Some(Value::Array(arr)) = root.pointer_mut(msg_ptr)
        {
            arr.push(serde_json::json!({
                "role": "assistant",
                "content": assistant_excerpt,
            }));
            arr.push(serde_json::json!({
                "role": "user",
                "content": tool_result_text,
            }));
            return serde_json::to_vec(&root).ok();
        }
        if let Some(prompt_ptr) = self.operation.request_mapping.prompt_path.as_deref()
            && let Some(Value::String(prompt)) = root.pointer_mut(prompt_ptr)
        {
            *prompt = if assistant_excerpt.trim().is_empty() {
                tool_result_text.to_string()
            } else {
                format!("Assistant:\n{assistant_excerpt}\n\n{tool_result_text}")
            };
            if let (Some(parent_ptr), Some(resp_id)) = (
                self.operation
                    .request_mapping
                    .parent_message_id_path
                    .as_deref(),
                state.response_message_id.as_ref(),
            ) && let Some(slot) = root.pointer_mut(parent_ptr)
            {
                *slot = resp_id.clone();
            }
            return serde_json::to_vec(&root).ok();
        }
        append_openai_style_tool_turn(body_bytes, assistant_excerpt, tool_result_text)
    }

    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String> {
        let val: Value = serde_json::from_slice(body_bytes).ok()?;
        Self::extract_first_string(&val, &self.operation.response_mapping.json_text_pointers)
            .or_else(|| {
                Self::extract_first_string(&val, &self.operation.response_mapping.content_pointers)
            })
            .or_else(|| {
                val.pointer("/choices/0/message/content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
    }

    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String> {
        let mut scratch = SiteSessionState::default();
        match self.parse_sse_frame(None, data_json, &mut scratch) {
            SiteSseFrame::ContentDelta(s) => Some(s),
            _ => None,
        }
    }

    fn parse_sse_frame(
        &self,
        event_name: Option<&str>,
        data_json: &str,
        state: &mut SiteSessionState,
    ) -> SiteSseFrame {
        let trimmed = data_json.trim();
        if let Some(evt) = event_name
            && self
                .operation
                .response_mapping
                .done_events
                .iter()
                .any(|d| d == evt)
        {
            return SiteSseFrame::Done;
        }
        if trimmed == "[DONE]"
            || self
                .operation
                .response_mapping
                .done_markers
                .iter()
                .any(|m| m == trimmed)
        {
            return SiteSseFrame::Done;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return SiteSseFrame::PassthroughRaw;
        };
        for ptr in &self.operation.response_mapping.message_id_pointers {
            if let Some(id_val) = val.pointer(ptr)
                && !id_val.is_null()
            {
                state.response_message_id = Some(id_val.clone());
                break;
            }
        }
        if let Some(thinking) =
            Self::extract_first_string(&val, &self.operation.response_mapping.thinking_pointers)
            && !thinking.is_empty()
        {
            state.in_thinking = true;
            return SiteSseFrame::PassthroughRaw;
        }
        if let Some(delta) =
            Self::extract_first_string(&val, &self.operation.response_mapping.content_pointers)
        {
            state.in_thinking = false;
            return SiteSseFrame::ContentDelta(delta);
        }
        if let Some(delta) = val
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            state.in_thinking = false;
            return SiteSseFrame::ContentDelta(delta.to_string());
        }
        SiteSseFrame::PassthroughRaw
    }

    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>> {
        let mut val: Value = serde_json::from_slice(body_bytes).ok()?;
        for ptr in &self.operation.response_mapping.json_text_pointers {
            if let Some(slot) = val.pointer_mut(ptr)
                && slot.is_string()
            {
                *slot = Value::String(clean_text.to_string());
                return serde_json::to_vec(&val).ok();
            }
        }
        if let Some(slot) = val.pointer_mut("/choices/0/message/content")
            && slot.is_string()
        {
            *slot = Value::String(clean_text.to_string());
            return serde_json::to_vec(&val).ok();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_policy::CustomProtocolRegistry;

    #[test]
    fn custom_json_adapter_enhances_chat_edit_and_keeps_upload_download_passive() {
        let mut reg = CustomProtocolRegistry::default();
        reg.upsert(CustomProtocolRegistry::builtin_template())
            .unwrap();

        let chat = reg
            .match_operation(
                "ai.example.com",
                443,
                "POST",
                "/api/v1/chat/completions",
                false,
            )
            .unwrap();
        let chat_adapter = CustomJsonSiteAdapter::from_match(chat);
        assert_eq!(
            chat_adapter.capability_level(),
            AdapterCapabilityLevel::ProtocolEnhanced
        );
        assert!(
            chat_adapter
                .adapter_key()
                .starts_with("custom_protocol:custom-web-ai-example:")
        );

        let req = serde_json::json!({
            "prompt": "hello",
            "conversation_id": "c1",
            "parent_message_id": "m0"
        });
        let injected = chat_adapter
            .inject_preamble(&serde_json::to_vec(&req).unwrap(), "[PREAMBLE]")
            .unwrap();
        let injected_val: Value = serde_json::from_slice(&injected).unwrap();
        assert!(
            injected_val["prompt"]
                .as_str()
                .unwrap()
                .starts_with("[PREAMBLE]")
        );
        assert_eq!(injected_val["conversation_id"], "c1");

        let mut state = SiteSessionState::default();
        assert_eq!(
            chat_adapter.parse_sse_frame(
                None,
                r#"{"choices":[{"delta":{"content":"hi"}}],"response_message_id":"m1"}"#,
                &mut state
            ),
            SiteSseFrame::ContentDelta("hi".to_string())
        );
        assert_eq!(state.response_message_id, Some(Value::String("m1".into())));

        let upload = reg
            .match_operation("ai.example.com", 443, "POST", "/api/v1/files/upload", false)
            .unwrap();
        assert_eq!(
            CustomJsonSiteAdapter::from_match(upload).capability_level(),
            AdapterCapabilityLevel::PassiveObserved
        );

        let download = reg
            .match_operation(
                "ai.example.com",
                443,
                "GET",
                "/api/v1/files/123/download",
                false,
            )
            .unwrap();
        assert_eq!(
            CustomJsonSiteAdapter::from_match(download).capability_level(),
            AdapterCapabilityLevel::PassiveObserved
        );
    }
}
