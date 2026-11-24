//! Structured Prompt Tool Protocol (`qioqio.tool.v1`) 与跨分片流式剥离解析器。
//!
//! 用于不原生提供 Function Calling API 的 AI Web/对话通道：
//! - 通过明确起止分隔符 `<<<QIOQIO_TOOL_CALL>>>` ... `<<<END_QIOQIO_TOOL_CALL>>>` 封装调用请求；
//! - 支持任意字节/字符边界分片喂入，绝不向终端用户泄露未剥离的协议分隔符或内部 JSON；
//! - 超长未闭合块或畸形 JSON 安全降级并告警，绝不阻塞或崩溃流式输出。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: &str = "qioqio.tool.v1";
pub const TOOL_CALL_START: &str = "<<<QIOQIO_TOOL_CALL>>>";
pub const TOOL_CALL_END: &str = "<<<END_QIOQIO_TOOL_CALL>>>";
const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptToolCall {
    pub protocol: String,
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PromptToolEvent {
    Text(String),
    ToolCall(PromptToolCall),
    MalformedProtocol(String),
}

#[derive(Debug, Default)]
enum ParserState {
    #[default]
    Outside,
    InsideEnvelope,
}

/// 跨 chunk 流式解析器：精确识别 `TOOL_CALL_START..TOOL_CALL_END` 协议块并向外部隐藏原始信封。
pub struct PromptToolStreamParser {
    state: ParserState,
    buf: String,
}

impl Default for PromptToolStreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptToolStreamParser {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: ParserState::Outside,
            buf: String::new(),
        }
    }

    pub fn push_chunk(&mut self, chunk: &str) -> Vec<PromptToolEvent> {
        let mut events = Vec::new();
        if chunk.is_empty() {
            return events;
        }
        self.buf.push_str(chunk);

        loop {
            match self.state {
                ParserState::Outside => {
                    if let Some(pos) = self.buf.find(TOOL_CALL_START) {
                        if pos > 0 {
                            let safe_prefix = self.buf[..pos].to_string();
                            events.push(PromptToolEvent::Text(safe_prefix));
                        }
                        self.buf.drain(..pos + TOOL_CALL_START.len());
                        self.state = ParserState::InsideEnvelope;
                        continue;
                    }
                    // Keep any trailing suffix that could be a prefix of TOOL_CALL_START
                    let keep = longest_possible_prefix_len(&self.buf, TOOL_CALL_START);
                    let emit_len = self.buf.len().saturating_sub(keep);
                    if emit_len > 0 {
                        let safe_end = floor_char_boundary(&self.buf, emit_len);
                        if safe_end > 0 {
                            let emitted = self.buf[..safe_end].to_string();
                            self.buf.drain(..safe_end);
                            events.push(PromptToolEvent::Text(emitted));
                        }
                    }
                    break;
                }
                ParserState::InsideEnvelope => {
                    if let Some(end_pos) = self.buf.find(TOOL_CALL_END) {
                        let raw_json = self.buf[..end_pos].trim().to_string();
                        self.buf.drain(..end_pos + TOOL_CALL_END.len());
                        self.state = ParserState::Outside;
                        match parse_tool_call_json(&raw_json) {
                            Ok(call) => events.push(PromptToolEvent::ToolCall(call)),
                            Err(err) => events.push(PromptToolEvent::MalformedProtocol(err)),
                        }
                        continue;
                    }
                    if self.buf.len() > MAX_ENVELOPE_BYTES {
                        let overflow_msg = format!(
                            "tool envelope exceeded {MAX_ENVELOPE_BYTES} bytes without terminator"
                        );
                        self.buf.clear();
                        self.state = ParserState::Outside;
                        events.push(PromptToolEvent::MalformedProtocol(overflow_msg));
                    }
                    break;
                }
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<PromptToolEvent> {
        let mut events = Vec::new();
        match self.state {
            ParserState::Outside => {
                if !self.buf.is_empty() {
                    events.push(PromptToolEvent::Text(std::mem::take(&mut self.buf)));
                }
            }
            ParserState::InsideEnvelope => {
                self.buf.clear();
                self.state = ParserState::Outside;
                events.push(PromptToolEvent::MalformedProtocol(
                    "unterminated tool call envelope at stream end".into(),
                ));
            }
        }
        events
    }
}

fn parse_tool_call_json(raw: &str) -> Result<PromptToolCall, String> {
    let trimmed = strip_optional_json_fence(raw);
    let call: PromptToolCall =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid tool envelope JSON: {e}"))?;
    if call.protocol != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported protocol '{}' (expected '{PROTOCOL_VERSION}')",
            call.protocol
        ));
    }
    if call.name.trim().is_empty() {
        return Err("tool call name must not be empty".into());
    }
    Ok(call)
}

fn strip_optional_json_fence(raw: &str) -> &str {
    let t = raw.trim();
    if let Some(after_start) = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```JSON"))
        .or_else(|| t.strip_prefix("```"))
        && let Some((inner, _)) = after_start.rsplit_once("```")
    {
        return inner.trim();
    }
    t
}

fn longest_possible_prefix_len(buf: &str, marker: &str) -> usize {
    let max_check = buf.len().min(marker.len().saturating_sub(1));
    for len in (1..=max_check).rev() {
        let start = buf.len() - len;
        if buf.is_char_boundary(start) && marker.starts_with(&buf[start..]) {
            return len;
        }
    }
    0
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[must_use]
pub fn format_tool_result_message(
    tool_id: &str,
    tool_name: &str,
    ok: bool,
    output: &Value,
    error: Option<&str>,
    delta_notice: Option<&str>,
) -> String {
    let payload = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "type": "tool_result",
        "id": tool_id,
        "name": tool_name,
        "ok": ok,
        "output": output,
        "error": error,
    });
    let mut msg = format!(
        "<<<QIOQIO_TOOL_RESULT>>>\n{}\n<<<END_QIOQIO_TOOL_RESULT>>>\nContinue your response to the user using this real tool result.",
        serde_json::to_string(&payload).unwrap_or_default()
    );
    if let Some(notice) = delta_notice
        && !notice.trim().is_empty()
    {
        msg.push_str("\n[CAPABILITY_SYNC] ");
        msg.push_str(notice.trim());
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_delimiter_across_single_char_chunks_without_leaking_envelope() {
        let full = concat!(
            "Checking runtime status now.\n",
            "<<<QIOQIO_TOOL_CALL>>>\n",
            "{\"protocol\":\"qioqio.tool.v1\",\"id\":\"c1\",\"name\":\"qioqio.runtime.status\",\"arguments\":{}}\n",
            "<<<END_QIOQIO_TOOL_CALL>>>\n",
            "Done."
        );
        let mut parser = PromptToolStreamParser::new();
        let mut collected_text = String::new();
        let mut calls = Vec::new();
        let mut errors = Vec::new();

        for ch in full.chars() {
            let mut s = [0u8; 4];
            let slice = ch.encode_utf8(&mut s);
            for ev in parser.push_chunk(slice) {
                match ev {
                    PromptToolEvent::Text(t) => collected_text.push_str(&t),
                    PromptToolEvent::ToolCall(c) => calls.push(c),
                    PromptToolEvent::MalformedProtocol(e) => errors.push(e),
                }
            }
        }
        for ev in parser.finish() {
            match ev {
                PromptToolEvent::Text(t) => collected_text.push_str(&t),
                PromptToolEvent::ToolCall(c) => calls.push(c),
                PromptToolEvent::MalformedProtocol(e) => errors.push(e),
            }
        }

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(collected_text, "Checking runtime status now.\n\nDone.");
        assert!(!collected_text.contains("QIOQIO_TOOL_CALL"));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "qioqio.runtime.status");
        assert_eq!(calls[0].id, "c1");
    }

    #[test]
    fn malformed_json_and_unterminated_envelope_degrade_safely() {
        let mut p = PromptToolStreamParser::new();
        let mut events =
            p.push_chunk("Hi <<<QIOQIO_TOOL_CALL>>>{bad json<<<END_QIOQIO_TOOL_CALL>>> end");
        events.extend(p.finish());
        assert!(matches!(events[0], PromptToolEvent::Text(ref s) if s == "Hi "));
        assert!(matches!(events[1], PromptToolEvent::MalformedProtocol(_)));
        assert!(matches!(events[2], PromptToolEvent::Text(ref s) if s == " end"));

        let mut p2 = PromptToolStreamParser::new();
        let mut ev2 =
            p2.push_chunk("Before <<<QIOQIO_TOOL_CALL>>>{\"protocol\":\"qioqio.tool.v1\"");
        ev2.extend(p2.finish());
        assert!(matches!(
            ev2.last(),
            Some(PromptToolEvent::MalformedProtocol(_))
        ));
    }
}
