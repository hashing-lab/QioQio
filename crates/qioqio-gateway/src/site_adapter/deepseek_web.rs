//! DeepSeek Web Adapter（`chat.deepseek.com`）。
//!
//! 真实边界与诚实退避：
//! - 支持标准非 PoW 对话接口注入与流式/JSON Tool Loop；
//! - 一旦检测到 `x-ds-pow-response`、PoW challenge/algorithm 响应或 403/429 风控挑战，
//!   立即退避为原始透传（**绝不**代算 PoW 或绕过 anti-bot 校验）。

use http::HeaderMap;
use serde_json::Value;

use super::{
    AdapterCapabilityLevel, ChallengeDetection, SiteAdapter, append_openai_style_tool_turn,
    inject_openai_style_preamble, known_sites,
};

pub struct DeepSeekWebAdapter;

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
        is_ds && (path.starts_with("/api/v0/chat/completion") || path.contains("chat/completions"))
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
            && matches!(status, 403 | 429)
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

    fn extract_json_assistant_text(&self, body_bytes: &[u8]) -> Option<String> {
        known_sites::OpenAiCompatAdapter.extract_json_assistant_text(body_bytes)
    }

    fn extract_sse_delta_text(&self, data_json: &str) -> Option<String> {
        if let Some(text) = known_sites::OpenAiCompatAdapter.extract_sse_delta_text(data_json) {
            return Some(text);
        }
        let val: Value = serde_json::from_str(data_json).ok()?;
        val.get("v").and_then(Value::as_str).map(str::to_string)
    }

    fn rewrite_json_assistant_text(&self, body_bytes: &[u8], clean_text: &str) -> Option<Vec<u8>> {
        known_sites::OpenAiCompatAdapter.rewrite_json_assistant_text(body_bytes, clean_text)
    }
}
