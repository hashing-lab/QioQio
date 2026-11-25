//! DeepSeek Web & Reasoner Adapter（`chat.deepseek.com` / `api.deepseek.com`）。
//!
//! 真实边界与诚实退避：
//! - 支持标准非 PoW 对话接口与原生 DeepSeek Web SSE (`ready` / `p` / `v` / `fragments` / `close`)；
//! - 严格区分 `thinking` (`reasoning_content` / `THINK`) 与正式回答内容 (`RESPONSE` / `content`)，
//!   绝不把思考链送入协议块解析或伪造 OpenAI 帧包装；
//! - 一旦检测到 `x-ds-pow-response`、PoW challenge/algorithm 响应或 403/429 风控挑战，
//!   立即退避为原始透传（**绝不**代算 PoW、绕过登录墙或伪造签名）。

use http::HeaderMap;
use serde_json::Value;

use super::{
    AdapterCapabilityLevel, ChallengeDetection, SiteAdapter, SiteSessionState, SiteSseFrame,
    append_openai_style_tool_turn, inject_openai_style_preamble, known_sites,
};

pub struct DeepSeekWebAdapter;

fn is_native_web_request(path: &str, req_body: &[u8]) -> bool {
    if path.starts_with("/api/v0/chat/") {
        return true;
    }
    serde_json::from_slice::<Value>(req_body)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .is_some_and(|obj| obj.contains_key("prompt") && !obj.contains_key("messages"))
}

impl SiteAdapter for DeepSeekWebAdapter {
    fn id(&self) -> &'static str {
        "deepseek_web"
    }

    fn capability_level(&self) -> AdapterCapabilityLevel {
        AdapterCapabilityLevel::ProtocolEnhanced
    }

    fn matches(&self, host: &str, path: &str) -> bool {
        let h = host.trim().to_ascii_lowercase();
        let is_ds = h == "chat.deepseek.com" || h.ends_with(".deepseek.com");
        is_ds
            && (path.starts_with("/api/v0/chat/completion")
                || path.starts_with("/api/v0/chat/edit_message")
                || path.starts_with("/api/v0/chat/regenerate")
                || path.starts_with("/api/v0/chat/continue")
                || path.contains("chat/completions"))
    }

    fn initial_session_state(&self, path: &str, req_body: &[u8]) -> SiteSessionState {
        let native_web = is_native_web_request(path, req_body);
        let parsed = serde_json::from_slice::<Value>(req_body).ok();
        let parent_message_id = parsed
            .as_ref()
            .and_then(|v| v.get("parent_message_id"))
            .filter(|v| !v.is_null())
            .cloned();
        let model = parsed
            .as_ref()
            .and_then(|v| v.get("model"))
            .and_then(Value::as_str)
            .map(str::to_string);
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
        body: &[u8],
        response_status: Option<u16>,
    ) -> ChallengeDetection {
        for (k, _) in headers {
            let lower = k.as_str().to_ascii_lowercase();
            if lower.starts_with("x-ds-pow") || lower == "cf-mitigated" {
                return ChallengeDetection {
                    blocked: true,
                    reason: Some(format!("deepseek_pow_header:{lower}")),
                };
            }
        }
        if let Some(status) = response_status
            && matches!(status, 401 | 403 | 429)
        {
            return ChallengeDetection {
                blocked: true,
                reason: Some(format!("deepseek_challenge_status:{status}")),
            };
        }
        if !body.is_empty()
            && let Ok(val) = serde_json::from_slice::<Value>(body)
            && let Some(obj) = val.as_object()
            && (obj.contains_key("pow_response")
                || obj.contains_key("challenge")
                || obj.get("data").and_then(|d| d.get("challenge")).is_some())
        {
            return ChallengeDetection {
                blocked: true,
                reason: Some("deepseek_pow_payload_detected".into()),
            };
        }
        ChallengeDetection::default()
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

    fn append_tool_result_turn_with_state(
        &self,
        body_bytes: &[u8],
        assistant_excerpt: &str,
        tool_result_text: &str,
        state: &SiteSessionState,
    ) -> Option<Vec<u8>> {
        let mut root: Value = serde_json::from_slice(body_bytes).ok()?;
        let obj = root.as_object_mut()?;
        if obj.contains_key("messages") {
            return append_openai_style_tool_turn(body_bytes, assistant_excerpt, tool_result_text);
        }
        if obj.contains_key("prompt") {
            let prompt_next = if assistant_excerpt.trim().is_empty() {
                tool_result_text.to_string()
            } else {
                format!("Assistant:\n{assistant_excerpt}\n\n{tool_result_text}")
            };
            obj.insert("prompt".into(), Value::String(prompt_next));
            if let Some(ref resp_id) = state.response_message_id {
                obj.insert("parent_message_id".into(), resp_id.clone());
            }
            return serde_json::to_vec(&root).ok();
        }
        None
    }

    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String> {
        if let Some(txt) = known_sites::OpenAiCompatAdapter.extract_json_assistant_text(body_bytes)
        {
            return Some(txt);
        }
        let val: Value = serde_json::from_slice(body_bytes).ok()?;
        val.pointer("/data/biz_data/chat_messages/0/content")
            .and_then(Value::as_str)
            .map(str::to_string)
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
        if matches!(event_name, Some("close" | "finish")) || trimmed == "[DONE]" {
            return SiteSseFrame::Done;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return SiteSseFrame::PassthroughRaw;
        };

        if let Some(rid) = val
            .get("response_message_id")
            .or_else(|| val.pointer("/v/response/message_id"))
        {
            state.response_message_id = Some(rid.clone());
            state.native_web = true;
        }
        if matches!(event_name, Some("ready")) {
            state.native_web = true;
            return SiteSseFrame::PassthroughRaw;
        }

        // OpenAI-compat / api.deepseek.com DeepSeek Reasoner format:
        if let Some(choice0) = val.get("choices").and_then(|c| c.get(0)) {
            let delta = choice0.get("delta");
            let has_reasoning = delta
                .and_then(|d| d.get("reasoning_content"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if let Some(content) = delta.and_then(|d| d.get("content")).and_then(Value::as_str)
                && !content.is_empty()
            {
                state.in_thinking = false;
                return SiteSseFrame::ContentDelta(content.to_string());
            }
            if has_reasoning {
                state.in_thinking = true;
                return SiteSseFrame::PassthroughRaw;
            }
            return SiteSseFrame::PassthroughRaw;
        }

        state.native_web = true;

        // Patch target ("p") tracking in DeepSeek Web SSE
        if let Some(p_str) = val.get("p").and_then(Value::as_str) {
            if p_str.contains("thinking") {
                state.in_thinking = true;
                return SiteSseFrame::PassthroughRaw;
            }
            if p_str == "response/content" || p_str.ends_with("/content") {
                state.in_thinking = false;
                if let Some(s) = val.get("v").and_then(Value::as_str) {
                    return if s.is_empty() {
                        SiteSseFrame::PassthroughRaw
                    } else {
                        SiteSseFrame::ContentDelta(s.to_string())
                    };
                }
            }
            if p_str == "response/fragments"
                && let Some(arr) = val.get("v").and_then(Value::as_array)
            {
                let mut content_out = String::new();
                for frag in arr {
                    let ftype = frag.get("type").and_then(Value::as_str).unwrap_or("");
                    if ftype.eq_ignore_ascii_case("THINK") {
                        state.in_thinking = true;
                    } else if ftype.eq_ignore_ascii_case("RESPONSE") {
                        state.in_thinking = false;
                        if let Some(c) = frag.get("content").and_then(Value::as_str) {
                            content_out.push_str(c);
                        }
                    }
                }
                return if content_out.is_empty() {
                    SiteSseFrame::PassthroughRaw
                } else {
                    SiteSseFrame::ContentDelta(content_out)
                };
            }
            if p_str == "response/status"
                && val.get("v").and_then(Value::as_str) == Some("FINISHED")
            {
                return SiteSseFrame::Done;
            }
        }

        // Incremental `{ "v": "token" }` (no "p" field): follow `in_thinking` state
        if let Some(s) = val.get("v").and_then(Value::as_str) {
            if state.in_thinking || s.is_empty() {
                return SiteSseFrame::PassthroughRaw;
            }
            return SiteSseFrame::ContentDelta(s.to_string());
        }

        // Initial snapshot object with `v.response.fragments`
        if let Some(arr) = val
            .pointer("/v/response/fragments")
            .and_then(Value::as_array)
        {
            let mut content_out = String::new();
            for frag in arr {
                let ftype = frag.get("type").and_then(Value::as_str).unwrap_or("");
                if ftype.eq_ignore_ascii_case("THINK") {
                    state.in_thinking = true;
                } else if ftype.eq_ignore_ascii_case("RESPONSE") {
                    state.in_thinking = false;
                    if let Some(c) = frag.get("content").and_then(Value::as_str) {
                        content_out.push_str(c);
                    }
                }
            }
            if !content_out.is_empty() {
                return SiteSseFrame::ContentDelta(content_out);
            }
        }

        SiteSseFrame::PassthroughRaw
    }

    fn encode_sse_text_frame(&self, text: &str, state: &SiteSessionState) -> Vec<u8> {
        if state.native_web {
            let chunk = serde_json::json!({ "v": text });
            format!("data: {chunk}\n\n").into_bytes()
        } else {
            let chunk = serde_json::json!({
                "id": "chatcmpl-qioqio-ds",
                "object": "chat.completion.chunk",
                "choices": [{
                    "index": 0,
                    "delta": { "content": text }
                }]
            });
            format!("data: {chunk}\n\n").into_bytes()
        }
    }

    fn encode_sse_error_frame(&self, err_msg: &str, state: &SiteSessionState) -> Vec<u8> {
        let chunk = serde_json::json!({
            "error": {
                "message": err_msg,
                "type": "qioqio_tool_loop_error"
            }
        });
        if state.native_web {
            format!("event: error\ndata: {chunk}\n\n").into_bytes()
        } else {
            format!("data: {chunk}\n\n").into_bytes()
        }
    }

    fn encode_sse_done_frame(&self, state: &SiteSessionState) -> Vec<u8> {
        if state.native_web {
            b"event: close\ndata: {}\n\n".to_vec()
        } else {
            b"data: [DONE]\n\n".to_vec()
        }
    }

    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>> {
        if let Some(out) =
            known_sites::OpenAiCompatAdapter.rewrite_json_assistant_text(body_bytes, clean_text)
        {
            return Some(out);
        }
        let mut val: Value = serde_json::from_slice(body_bytes).ok()?;
        if let Some(msg) = val
            .pointer_mut("/data/biz_data/chat_messages/0")
            .and_then(Value::as_object_mut)
        {
            msg.insert("content".into(), Value::String(clean_text.to_string()));
            return serde_json::to_vec(&val).ok();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepseek_native_sse_separates_thinking_chains_session_id_and_emits_native_frames() {
        let adapter = DeepSeekWebAdapter;
        assert!(adapter.matches("chat.deepseek.com", "/api/v0/chat/completion"));
        let mut state = adapter.initial_session_state(
            "/api/v0/chat/completion",
            br#"{"chat_session_id":"s1","parent_message_id":null,"prompt":"Hello"}"#,
        );
        assert!(state.native_web);

        // ready event captures response_message_id cleanly
        assert_eq!(
            adapter.parse_sse_frame(
                Some("ready"),
                r#"{"request_message_id":10,"response_message_id":11}"#,
                &mut state
            ),
            SiteSseFrame::PassthroughRaw
        );
        assert_eq!(state.response_message_id, Some(serde_json::json!(11)));

        // thinking fragment must NOT leak into prompt_tool ContentDelta!
        assert_eq!(
            adapter.parse_sse_frame(
                None,
                r#"{"p":"response/thinking_content","o":"APPEND","v":"internal plan "}"#,
                &mut state
            ),
            SiteSseFrame::PassthroughRaw
        );
        assert_eq!(
            adapter.parse_sse_frame(None, r#"{"v":"more secret thought"}"#, &mut state),
            SiteSseFrame::PassthroughRaw
        );

        // switching to response/content resumes ContentDelta extraction
        assert_eq!(
            adapter.parse_sse_frame(
                None,
                r#"{"p":"response/content","o":"APPEND","v":"Answer: "}"#,
                &mut state
            ),
            SiteSseFrame::ContentDelta("Answer: ".into())
        );
        assert_eq!(
            adapter.parse_sse_frame(None, r#"{"v":"42"}"#, &mut state),
            SiteSseFrame::ContentDelta("42".into())
        );
        assert_eq!(
            adapter.parse_sse_frame(Some("close"), r#"{}"#, &mut state),
            SiteSseFrame::Done
        );

        // Native SSE frames use {"v":...} and event: close, never fake OpenAI choices!
        let text_frame = String::from_utf8(adapter.encode_sse_text_frame("ok", &state)).unwrap();
        assert!(text_frame.contains(r#""v":"ok""#));
        assert!(!text_frame.contains("choices"));
        assert!(
            String::from_utf8(adapter.encode_sse_done_frame(&state))
                .unwrap()
                .contains("event: close")
        );

        // Chaining follow-up turn injects response_message_id as parent_message_id
        let next_req = adapter
            .append_tool_result_turn_with_state(
                br#"{"chat_session_id":"s1","parent_message_id":null,"prompt":"Hello"}"#,
                "Answer: 42",
                "<<<QIOQIO_TOOL_RESULT>>>",
                &state,
            )
            .unwrap();
        let next_val: Value = serde_json::from_slice(&next_req).unwrap();
        assert_eq!(next_val["parent_message_id"], 11);
        assert!(
            next_val["prompt"]
                .as_str()
                .unwrap()
                .contains("<<<QIOQIO_TOOL_RESULT>>>")
        );
    }

    #[test]
    fn deepseek_pow_and_challenge_fail_closed_to_passthrough() {
        let adapter = DeepSeekWebAdapter;
        let mut headers = HeaderMap::new();
        headers.insert("x-ds-pow-response", "eyJ...=".parse().unwrap());
        assert!(adapter.detect_pow_or_challenge(&headers, b"", None).blocked);
        assert!(
            adapter
                .detect_pow_or_challenge(&HeaderMap::new(), b"", Some(403))
                .blocked
        );
        assert!(
            adapter
                .detect_pow_or_challenge(
                    &HeaderMap::new(),
                    br#"{"data":{"challenge":"abc"}}"#,
                    Some(200)
                )
                .blocked
        );
    }
}
