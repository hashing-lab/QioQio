//! 轻量流式 JSON 扫描器：零 DOM 分配提取与字节区间改写顶层 `"model"` 字段。
//!
//! 解决大模型多模态 / 长上下文请求在内存中整树解析 `serde_json::Value`
//! 导致的 5x-8x 内存膨胀问题：单遍扫描字节流追踪深度，仅记录根对象 `{`
//! 偏移与顶层 `"model"` 字符串值的字节起止位置。

use bytes::{BufMut, Bytes, BytesMut};

/// 最大记录的键名 / model 名长度（超长则跳过不改写）。
const MAX_KEY_BYTES: usize = 256;
const MAX_MODEL_BYTES: usize = 1024;

/// 顶层 `"model"` 字段的字符串值切片定位（含首尾双引号 `[value_start..value_end]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpan {
    pub value_start: usize,
    pub value_end: usize,
    pub value: String,
}

/// 扫描结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanResult {
    /// 整个输入是否为合法闭合的顶层 JSON 对象（`{ ... }`）。
    pub is_json_object: bool,
    /// 根对象 `{` 所在的字节偏移。
    pub open_brace_offset: Option<usize>,
    /// 根对象是否至少包含一个键值对（决定无 `"model"` 时插入是否需要逗号）。
    pub has_fields: bool,
    /// 顶层 `"model"` 字段定位（若存在且值为字符串）。
    pub model_span: Option<ModelSpan>,
}

impl ScanResult {
    /// 提取原始 `model` 字符串（仅合法对象且顶层 `"model"` 为字符串时返回）。
    #[must_use]
    pub fn original_model(&self) -> Option<&str> {
        if !self.is_json_object {
            return None;
        }
        self.model_span.as_ref().map(|span| span.value.as_str())
    }
}

/// 生成对已扫描字节串（或溢写文件）的局部拼接计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRewritePlan {
    /// 需要删除替换的原字节起点。
    pub splice_offset: usize,
    /// 需要删除的原字节长度（替换既有 `"model"` 值时 > 0；插入新键时为 0）。
    pub delete_len: usize,
    /// 插入的 JSON 字节片段。
    pub insert_bytes: Vec<u8>,
}

impl ScanResult {
    /// 计算把顶层 `"model"` 改写为 `new_model` 的最小字节拼接计划。
    ///
    /// 非 JSON 对象或格式非法时返回 `None`（调用方 fail-safe 原样透传）。
    #[must_use]
    pub fn rewrite_plan(&self, new_model: &str) -> Option<ModelRewritePlan> {
        if !self.is_json_object {
            return None;
        }
        let encoded_model = serde_json::to_vec(new_model).ok()?;
        if let Some(span) = &self.model_span {
            return Some(ModelRewritePlan {
                splice_offset: span.value_start,
                delete_len: span.value_end - span.value_start,
                insert_bytes: encoded_model,
            });
        }
        let open_brace = self.open_brace_offset?;
        let mut insert_bytes = Vec::with_capacity(10 + encoded_model.len());
        insert_bytes.extend_from_slice(br#""model":"#);
        insert_bytes.extend_from_slice(&encoded_model);
        if self.has_fields {
            insert_bytes.push(b',');
        }
        Some(ModelRewritePlan {
            splice_offset: open_brace + 1,
            delete_len: 0,
            insert_bytes,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanState {
    WaitOpen,
    ExpectKeyOrClose,
    InKey {
        escape: bool,
        buf: Vec<u8>,
        too_long: bool,
    },
    ExpectColon {
        is_model: bool,
    },
    ExpectValue {
        is_model: bool,
    },
    InModelValue {
        start: usize,
        escape: bool,
        buf: Vec<u8>,
        too_long: bool,
    },
    InIgnoredStringValue {
        escape: bool,
    },
    InNestedValue {
        in_string: bool,
        escape: bool,
    },
    InPrimitiveValue,
    AfterValue,
    Done,
    Failed,
}

/// 增量流式 JSON 顶层 `"model"` 扫描器。
#[derive(Debug, Clone)]
pub struct StreamingModelScanner {
    offset: usize,
    depth: usize,
    state: ScanState,
    open_brace_offset: Option<usize>,
    has_fields: bool,
    model_span: Option<ModelSpan>,
}

impl Default for StreamingModelScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingModelScanner {
    /// 构造扫描器。
    #[must_use]
    pub fn new() -> Self {
        Self {
            offset: 0,
            depth: 0,
            state: ScanState::WaitOpen,
            open_brace_offset: None,
            has_fields: false,
            model_span: None,
        }
    }

    /// 喂入一段分片字节（支持任意分片边界）。
    pub fn push(&mut self, chunk: &[u8]) {
        for &b in chunk {
            let pos = self.offset;
            self.offset += 1;
            self.step(pos, b);
        }
    }

    /// 完成扫描并输出定位结果。
    #[must_use]
    pub fn finish(self) -> ScanResult {
        ScanResult {
            is_json_object: matches!(self.state, ScanState::Done) && self.open_brace_offset.is_some(),
            open_brace_offset: self.open_brace_offset,
            has_fields: self.has_fields,
            model_span: self.model_span,
        }
    }

    fn step(&mut self, pos: usize, b: u8) {
        match &mut self.state {
            ScanState::Failed => {}
            ScanState::WaitOpen => {
                if is_json_ws(b) {
                    return;
                }
                if b == b'{' {
                    self.open_brace_offset = Some(pos);
                    self.depth = 1;
                    self.state = ScanState::ExpectKeyOrClose;
                } else {
                    self.state = ScanState::Failed;
                }
            }
            ScanState::ExpectKeyOrClose => {
                if is_json_ws(b) {
                    return;
                }
                match b {
                    b'"' => {
                        self.has_fields = true;
                        self.state = ScanState::InKey {
                            escape: false,
                            buf: Vec::with_capacity(16),
                            too_long: false,
                        };
                    }
                    b'}' => {
                        self.depth = 0;
                        self.state = ScanState::Done;
                    }
                    _ => self.state = ScanState::Failed,
                }
            }
            ScanState::InKey {
                escape,
                buf,
                too_long,
            } => {
                if *escape {
                    *escape = false;
                    push_bounded(buf, b, MAX_KEY_BYTES, too_long);
                } else if b == b'\\' {
                    *escape = true;
                    push_bounded(buf, b, MAX_KEY_BYTES, too_long);
                } else if b == b'"' {
                    let is_model = !*too_long
                        && (buf.as_slice() == b"model"
                            || (buf.contains(&b'\\')
                                && decode_json_string_content(buf).as_deref() == Some("model")));
                    self.state = ScanState::ExpectColon { is_model };
                } else {
                    push_bounded(buf, b, MAX_KEY_BYTES, too_long);
                }
            }
            ScanState::ExpectColon { is_model } => {
                if is_json_ws(b) {
                    return;
                }
                if b == b':' {
                    self.state = ScanState::ExpectValue {
                        is_model: *is_model,
                    };
                } else {
                    self.state = ScanState::Failed;
                }
            }
            ScanState::ExpectValue { is_model } => {
                if is_json_ws(b) {
                    return;
                }
                let is_model = *is_model;
                match b {
                    b'"' => {
                        if is_model {
                            self.state = ScanState::InModelValue {
                                start: pos,
                                escape: false,
                                buf: Vec::with_capacity(64),
                                too_long: false,
                            };
                        } else {
                            self.state = ScanState::InIgnoredStringValue { escape: false };
                        }
                    }
                    b'{' | b'[' => {
                        self.depth += 1;
                        self.state = ScanState::InNestedValue {
                            in_string: false,
                            escape: false,
                        };
                    }
                    b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                        self.state = ScanState::InPrimitiveValue;
                    }
                    _ => self.state = ScanState::Failed,
                }
            }
            ScanState::InModelValue {
                start,
                escape,
                buf,
                too_long,
            } => {
                if *escape {
                    *escape = false;
                    push_bounded(buf, b, MAX_MODEL_BYTES, too_long);
                } else if b == b'\\' {
                    *escape = true;
                    push_bounded(buf, b, MAX_MODEL_BYTES, too_long);
                } else if b == b'"' {
                    if !*too_long
                        && let Some(value) = decode_json_string_content(buf)
                    {
                        self.model_span = Some(ModelSpan {
                            value_start: *start,
                            value_end: pos + 1,
                            value,
                        });
                    }
                    self.state = ScanState::AfterValue;
                } else {
                    push_bounded(buf, b, MAX_MODEL_BYTES, too_long);
                }
            }
            ScanState::InIgnoredStringValue { escape } => {
                if *escape {
                    *escape = false;
                } else if b == b'\\' {
                    *escape = true;
                } else if b == b'"' {
                    self.state = ScanState::AfterValue;
                }
            }
            ScanState::InNestedValue { in_string, escape } => {
                if *in_string {
                    if *escape {
                        *escape = false;
                    } else if b == b'\\' {
                        *escape = true;
                    } else if b == b'"' {
                        *in_string = false;
                    }
                } else {
                    match b {
                        b'"' => *in_string = true,
                        b'{' | b'[' => self.depth += 1,
                        b'}' | b']' => {
                            self.depth -= 1;
                            if self.depth == 1 {
                                self.state = ScanState::AfterValue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            ScanState::InPrimitiveValue => {
                if b == b',' {
                    self.state = ScanState::ExpectKeyOrClose;
                } else if b == b'}' {
                    self.depth = 0;
                    self.state = ScanState::Done;
                } else if is_json_ws(b) {
                    self.state = ScanState::AfterValue;
                }
            }
            ScanState::AfterValue => {
                if is_json_ws(b) {
                    return;
                }
                match b {
                    b',' => self.state = ScanState::ExpectKeyOrClose,
                    b'}' => {
                        self.depth = 0;
                        self.state = ScanState::Done;
                    }
                    _ => self.state = ScanState::Failed,
                }
            }
            ScanState::Done => {
                if !is_json_ws(b) {
                    self.state = ScanState::Failed;
                }
            }
        }
    }
}

fn push_bounded(buf: &mut Vec<u8>, b: u8, cap: usize, too_long: &mut bool) {
    if !*too_long {
        if buf.len() < cap {
            buf.push(b);
        } else {
            *too_long = true;
        }
    }
}

fn is_json_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn decode_json_string_content(inner: &[u8]) -> Option<String> {
    if !inner.contains(&b'\\') {
        return std::str::from_utf8(inner).ok().map(str::to_string);
    }
    let mut wrapped = Vec::with_capacity(inner.len() + 2);
    wrapped.push(b'"');
    wrapped.extend_from_slice(inner);
    wrapped.push(b'"');
    serde_json::from_slice::<String>(&wrapped).ok()
}

/// 一次性扫描内存切片。
#[must_use]
pub fn scan_bytes(bytes: &[u8]) -> ScanResult {
    let mut scanner = StreamingModelScanner::new();
    scanner.push(bytes);
    scanner.finish()
}

/// 零 DOM 拼接改写内存中 JSON 字节串的顶层 `"model"` 字段。
#[must_use]
pub fn rewrite_model_bytes(bytes: &Bytes, scan: &ScanResult, new_model: &str) -> Option<Bytes> {
    let plan = scan.rewrite_plan(new_model)?;
    let new_len = bytes.len() - plan.delete_len + plan.insert_bytes.len();
    let mut out = BytesMut::with_capacity(new_len);
    out.put_slice(&bytes[..plan.splice_offset]);
    out.put_slice(&plan.insert_bytes);
    out.put_slice(&bytes[plan.splice_offset + plan.delete_len..]);
    Some(out.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_rewrites_top_level_model_ignoring_nested() {
        let raw = br#"  {
            "messages": [
                {"role": "user", "content": "{\"model\":\"fake-inside-string\"}", "model": "nested-model"}
            ],
            "tools": [{"name": "a", "input_schema": {"model": "deep"}}],
            "model": "claude-sonnet-4",
            "stream": true
        }  "#;
        let scan = scan_bytes(raw);
        assert!(scan.is_json_object);
        assert_eq!(scan.original_model(), Some("claude-sonnet-4"));

        let rewritten = rewrite_model_bytes(&Bytes::from_static(raw), &scan, "mock-strong")
            .expect("rewritten");
        let parsed: serde_json::Value = serde_json::from_slice(&rewritten).unwrap();
        assert_eq!(parsed["model"], "mock-strong");
        assert_eq!(parsed["messages"][0]["model"], "nested-model");
        assert_eq!(parsed["tools"][0]["input_schema"]["model"], "deep");
        assert_eq!(parsed["stream"], true);
    }

    #[test]
    fn incremental_one_byte_feeding_matches_single_chunk() {
        let raw = br#"{"stream":false,"\u006dodel":"gpt-\"5\"","input":[{"model":"inner"}]}"#;
        let whole = scan_bytes(raw);
        let mut inc = StreamingModelScanner::new();
        for b in raw {
            inc.push(std::slice::from_ref(b));
        }
        let inc_res = inc.finish();
        assert_eq!(whole, inc_res);
        assert_eq!(inc_res.original_model(), Some(r#"gpt-"5""#));

        let out = rewrite_model_bytes(&Bytes::from_static(raw), &inc_res, "o3-mini").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["model"], "o3-mini");
        assert_eq!(parsed["input"][0]["model"], "inner");
    }

    #[test]
    fn inserts_model_when_absent_on_empty_or_nonempty_object() {
        let empty = Bytes::from_static(b"{}");
        let scan_empty = scan_bytes(&empty);
        assert!(scan_empty.is_json_object);
        assert_eq!(scan_empty.original_model(), None);
        let out_empty = rewrite_model_bytes(&empty, &scan_empty, "mock-fast").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out_empty).unwrap();
        assert_eq!(parsed, serde_json::json!({"model": "mock-fast"}));

        let non_empty = Bytes::from_static(b"{\"messages\":[1,2,3]}");
        let scan_non_empty = scan_bytes(&non_empty);
        let out_non_empty = rewrite_model_bytes(&non_empty, &scan_non_empty, "mock-fast").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out_non_empty).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"model": "mock-fast", "messages": [1, 2, 3]})
        );
    }

    #[test]
    fn rejects_non_object_or_truncated_json() {
        assert!(!scan_bytes(br#"[1, 2, 3]"#).is_json_object);
        assert!(!scan_bytes(br#"{"model":"x""#).is_json_object);
        assert!(!scan_bytes(b"not json").is_json_object);
        assert!(
            rewrite_model_bytes(
                &Bytes::from_static(b"[1]"),
                &scan_bytes(b"[1]"),
                "mock-fast"
            )
            .is_none()
        );
    }

    #[test]
    fn handles_large_2mib_payload_without_dom() {
        let big_text = "a".repeat(2 * 1024 * 1024);
        let raw = format!(r#"{{"messages":[{{"role":"user","content":"{big_text}"}}],"model":"claude-opus"}}"#);
        let bytes = Bytes::from(raw);
        let scan = scan_bytes(&bytes);
        assert!(scan.is_json_object);
        assert_eq!(scan.original_model(), Some("claude-opus"));
        let out = rewrite_model_bytes(&bytes, &scan, "mock-strong").unwrap();
        assert!(out.ends_with(br#","model":"mock-strong"}"#));
    }
}
