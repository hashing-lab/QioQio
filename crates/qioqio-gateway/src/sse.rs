//! SSE（`text/event-stream`）增量解析。
//!
//! 逐字节喂入、逐事件产出：处理 CRLF/LF/CR 行结束、多行 `data:`、跨 chunk
//! 分片；行缓冲有硬上限（超限返回 [`SseDecodeError::Overflow`]，**绝不**
//! 丢失或改写已喂入的正文——扫描失败只影响 usage 解析，不影响转发内容）。
//!
//! W3C eventsource 语法子集：`data:` / `event:` / `id:` / `:` 注释 / `retry:`
//! （retry 值解析但不消费——本 crate 不做重连调度）。

/// 单个已完结 SSE 事件（多行 data 已按 `\n` 连接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

impl SseEvent {
    fn empty() -> Self {
        Self {
            event: None,
            data: String::new(),
            id: None,
        }
    }

    /// `data:` 是否为 JSON（usage 解析前置判断；失败不影响转发）。
    pub fn data_json(&self) -> Option<serde_json::Value> {
        serde_json::from_str(self.data.trim_start()).ok()
    }
}

/// 解码失败（只有缓冲超限一种；其余畸形输入按行内容忽略，保持鲁棒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseDecodeError {
    /// 单个未完结事件超过缓冲上限。
    Overflow,
}

/// 增量 SSE 解码器（有界行缓冲；跨 chunk 分片安全）。
#[derive(Debug)]
pub struct SseDecoder {
    buf: Vec<u8>,
    max_buffer: usize,
    /// 已见行缓冲（当前事件的部分行）。
    lines: Vec<String>,
    event: SseEvent,
    data_lines: Vec<String>,
    ended: bool,
}

/// 默认单事件缓冲上限（1 MiB；LLM SSE 单事件远小于此）。
pub const DEFAULT_MAX_EVENT_BYTES: usize = 1024 * 1024;

impl SseDecoder {
    pub fn new(max_buffer: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_buffer: max_buffer.max(1),
            lines: Vec::new(),
            event: SseEvent::empty(),
            data_lines: Vec::new(),
            ended: false,
        }
    }

    /// 喂入一段字节，返回本次新完结的事件（顺序保持）。
    ///
    /// # Errors
    /// 未完结事件超过缓冲上限（[`SseDecodeError::Overflow`]）。此后解码器
    /// 进入 poisoned 状态：继续 `push` 恒返回 Overflow（调用方应停用扫描）。
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, SseDecodeError> {
        if self.ended {
            return Err(SseDecodeError::Overflow);
        }
        self.buf.extend_from_slice(chunk);
        if self.buf.len() > self.max_buffer {
            self.ended = true;
            return Err(SseDecodeError::Overflow);
        }
        let mut out = Vec::new();
        while let Some((line, consumed)) = next_line(&self.buf) {
            self.buf.drain(..consumed);
            if let Some(event) = self.feed_line(&line) {
                out.push(event);
            }
            if self.buf.len() > self.max_buffer {
                self.ended = true;
                return Err(SseDecodeError::Overflow);
            }
        }
        Ok(out)
    }

    /// 上游流结束：把未完结（未跟空行）的事件冲出来（RFC：EOF 也终结事件）。
    pub fn finish(&mut self) -> Vec<SseEvent> {
        self.ended = true;
        let pending = std::mem::take(&mut self.lines);
        if pending.is_empty()
            && self.event.event.is_none()
            && self.data_lines.is_empty()
            && self.event.id.is_none()
        {
            return Vec::new();
        }
        for line in pending {
            self.apply_field(&line);
        }
        let mut event = std::mem::replace(&mut self.event, SseEvent::empty());
        event.data = self.data_lines.split_off(0).join("\n");
        vec![event]
    }

    /// 一行（无行结束符）；空行 = 事件分派。
    fn feed_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            // 空行：只有当事件有任何字段时才分派（前导空行忽略）。
            if self.event.event.is_none()
                && self.event.id.is_none()
                && self.data_lines.is_empty()
                && self.lines.is_empty()
            {
                return None;
            }
            for pending in std::mem::take(&mut self.lines) {
                self.apply_field(&pending);
            }
            self.event.data = self.data_lines.split_off(0).join("\n");
            return Some(std::mem::replace(&mut self.event, SseEvent::empty()));
        }
        self.lines.push(line.to_string());
        None
    }

    fn apply_field(&mut self, line: &str) {
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "data" => self.data_lines.push(value.to_string()),
            "event" => self.event.event = Some(value.to_string()),
            "id" => self.event.id = Some(value.to_string()),
            // `:` 注释与 `retry:` 不消费（无重连调度）。
            _ => {}
        }
    }
}

/// 从缓冲取一行（`\n` / `\r\n` / `\r` 行结束；返回 (行内容, 消耗字节数)）。
fn next_line(buf: &[u8]) -> Option<(String, usize)> {
    let pos = buf.iter().position(|&b| b == b'\n' || b == b'\r')?;
    let raw = &buf[..pos];
    let consumed = if buf[pos] == b'\r' && buf.get(pos + 1) == Some(&b'\n') {
        pos + 2
    } else {
        pos + 1
    };
    let line = String::from_utf8_lossy(raw).to_string();
    Some((line, consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_of(events: &[SseEvent]) -> Vec<&str> {
        events.iter().map(|e| e.data.as_str()).collect()
    }

    #[test]
    fn parses_lf_events_and_multi_line_data() {
        let mut dec = SseDecoder::new(4096);
        let events = dec.push(b"data: one\ndata: two\nevent: add\n\n").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "one\ntwo");
        assert_eq!(events[0].event.as_deref(), Some("add"));
    }

    #[test]
    fn parses_crlf_and_cr_line_endings() {
        let mut dec = SseDecoder::new(4096);
        let events = dec
            .push(b"data: a\r\ndata: b\r\n\r\ndata: c\rdata: d\r\r")
            .unwrap();
        assert_eq!(data_of(&events), vec!["a\nb", "c\nd"]);
    }

    #[test]
    fn fragmented_across_arbitrary_chunk_boundaries() {
        let payload = b"event: message_start\ndata: {\"a\":1}\n\ndata: {\"b\":2}\n\n";
        let mut dec = SseDecoder::new(4096);
        let mut events = Vec::new();
        // 逐字节喂入仍产出完整事件（跨分片安全）。
        for byte in payload {
            events.extend(dec.push(std::slice::from_ref(byte)).unwrap());
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("message_start"));
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[1].data, "{\"b\":2}");
    }

    #[test]
    fn comments_and_retry_ignored() {
        let mut dec = SseDecoder::new(4096);
        let events = dec
            .push(b": keep-alive comment\nretry: 3000\ndata: x\n\n")
            .unwrap();
        assert_eq!(data_of(&events), vec!["x"]);
    }

    #[test]
    fn leading_blank_lines_do_not_dispatch_empty_events() {
        let mut dec = SseDecoder::new(4096);
        let events = dec.push(b"\n\n\ndata: real\n\n").unwrap();
        assert_eq!(data_of(&events), vec!["real"]);
    }

    #[test]
    fn finish_flushes_trailing_event_without_final_blank_line() {
        let mut dec = SseDecoder::new(4096);
        assert!(dec.push(b"data: tail\n").unwrap().is_empty());
        let events = dec.finish();
        assert_eq!(data_of(&events), vec!["tail"]);
    }

    #[test]
    fn overflow_is_explicit_and_poisons_decoder_only() {
        let mut dec = SseDecoder::new(8);
        // 一次喂入超限 → Overflow。
        assert_eq!(
            dec.push(b"data: too-long-event\n"),
            Err(SseDecodeError::Overflow)
        );
        // 完整事件在限内正常产出。
        let mut dec2 = SseDecoder::new(16);
        assert_eq!(data_of(&dec2.push(b"data: ok\n\n").unwrap()), vec!["ok"]);
    }

    #[test]
    fn id_field_is_kept() {
        let mut dec = SseDecoder::new(4096);
        let events = dec.push(b"id: 42\ndata: x\n\n").unwrap();
        assert_eq!(events[0].id.as_deref(), Some("42"));
    }

    #[test]
    fn data_json_tolerates_non_json() {
        let mut dec = SseDecoder::new(4096);
        let events = dec.push(b"data: [DONE]\n\n").unwrap();
        assert!(events[0].data_json().is_none());
        let mut dec2 = SseDecoder::new(4096);
        let events = dec2.push(b"data: {\"k\":1}\n\n").unwrap();
        assert_eq!(events[0].data_json().unwrap()["k"], 1);
    }
}
