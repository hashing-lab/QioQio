//! 请求/响应 JSON 内联 Base64 大文件剥离与多轮 LLM 对话分块去重。
//!
//! 职责：
//! - [`strip_inline_media`]：识别 JSON 中的 Data URI、Anthropic/OpenAI/Gemini
//!   结构化 Base64 媒体字段以及启发式二进制 Base64 串，解码并剥离至独立存储，
//!   正文保留 `[qioqio:media sha256=… mime=… bytes=…]` 占位符及全部周围文本；
//! - [`deconstruct_llm_chunks`] / [`reconstruct_llm_chunks`]：对多轮 LLM 对话
//!   的 `messages` / `input` / `tools` / `system` 元素按内容哈希拆块，消除多轮
//!   重发导致的 $O(N^2)$ 存储膨胀。

use std::collections::HashSet;

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 显式 Base64 媒体字段的最小剥离字符数（4 KiB，约 3 KiB 原始文件）。
pub const DEFAULT_MIN_BASE64_STRIP_CHARS: usize = 4096;
/// 无结构字段提示时的启发式 Base64 剥离最小字符数（16 KiB）。
pub const DEFAULT_HEURISTIC_BASE64_MIN_CHARS: usize = 16 * 1024;
/// 多轮对话分块去重的最小单块字节数（2 KiB）。
pub const DEFAULT_MIN_CHUNK_BYTES: usize = 2048;

const CHUNK_MARKER_KEY: &str = "$qioqioChunk";

/// 从正文中剥离出的单个内联媒体文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedMedia {
    pub sha256: String,
    pub side: String,
    pub mime: String,
    pub raw_bytes: Vec<u8>,
}

/// 剥离结果：清理后的文本与被剥离的唯一媒体清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripResult {
    pub cleaned_text: String,
    pub media: Vec<ExtractedMedia>,
}

/// 计算 SHA-256 十六进制小写摘要。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 从文本正文 JSON 中剥离内联大文件 Base64，保留全部文本上下文。
///
/// 未发现需剥离的 Base64 或非 JSON 文本时原样返回（不改动格式与空格）。
#[must_use]
pub fn strip_inline_media(text: &str, side: &str, min_b64_chars: usize) -> StripResult {
    let trimmed = text.trim_start();
    if text.len() < min_b64_chars || !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return StripResult {
            cleaned_text: text.to_string(),
            media: Vec::new(),
        };
    }
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return StripResult {
            cleaned_text: text.to_string(),
            media: Vec::new(),
        };
    };

    let mut state = StripState {
        side,
        min_b64_chars,
        seen_hashes: HashSet::new(),
        media: Vec::new(),
        changed: false,
    };
    strip_value(&mut value, &mut state);

    if !state.changed {
        return StripResult {
            cleaned_text: text.to_string(),
            media: Vec::new(),
        };
    }
    let cleaned_text = serde_json::to_string(&value).unwrap_or_else(|_| text.to_string());
    StripResult {
        cleaned_text,
        media: state.media,
    }
}

struct StripState<'a> {
    side: &'a str,
    min_b64_chars: usize,
    seen_hashes: HashSet<String>,
    media: Vec<ExtractedMedia>,
    changed: bool,
}

impl StripState<'_> {
    fn record_media(&mut self, mime: String, raw_bytes: Vec<u8>) -> String {
        let sha256 = sha256_hex(&raw_bytes);
        let placeholder = format!(
            "[qioqio:media sha256={sha256} mime={mime} bytes={}]",
            raw_bytes.len()
        );
        if self.seen_hashes.insert(sha256.clone()) {
            self.media.push(ExtractedMedia {
                sha256,
                side: self.side.to_string(),
                mime,
                raw_bytes,
            });
        }
        self.changed = true;
        placeholder
    }
}

fn strip_value(value: &mut Value, state: &mut StripState<'_>) {
    match value {
        Value::String(s) => {
            if let Some(replacement) = try_strip_data_uri(s, state) {
                *s = replacement;
            } else if let Some(replacement) = try_strip_heuristic_base64(s, state) {
                *s = replacement;
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_value(item, state);
            }
        }
        Value::Object(map) => {
            let has_base64_hint = map.get("type").and_then(Value::as_str) == Some("base64")
                || map.contains_key("media_type")
                || map.contains_key("mime_type")
                || map.contains_key("mimeType")
                || map.contains_key("mediaType");
            let hinted_mime = map
                .get("media_type")
                .or_else(|| map.get("mime_type"))
                .or_else(|| map.get("mimeType"))
                .or_else(|| map.get("mediaType"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let filename = map
                .get("filename")
                .or_else(|| map.get("file_name"))
                .and_then(Value::as_str)
                .map(str::to_string);

            let mut skip_key: Option<&'static str> = None;
            if has_base64_hint
                && let Some(Value::String(data)) = map.get_mut("data")
                && data.len() >= state.min_b64_chars
            {
                if let Some(rep) = try_strip_data_uri(data, state) {
                    *data = rep;
                    skip_key = Some("data");
                } else if let Some(raw) = decode_base64_flexible(data) {
                    let mime = hinted_mime
                        .clone()
                        .or_else(|| detect_mime_from_magic(&raw).map(str::to_string))
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    *data = state.record_media(mime, raw);
                    skip_key = Some("data");
                }
            }

            if let Some(Value::String(file_data)) = map.get_mut("file_data")
                && file_data.len() >= state.min_b64_chars
            {
                if let Some(rep) = try_strip_data_uri(file_data, state) {
                    *file_data = rep;
                    skip_key = Some("file_data");
                } else if let Some(raw) = decode_base64_flexible(file_data) {
                    let mime = hinted_mime
                        .clone()
                        .or_else(|| detect_mime_from_magic(&raw).map(str::to_string))
                        .or_else(|| filename.as_deref().and_then(mime_from_filename))
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    *file_data = state.record_media(mime, raw);
                    skip_key = Some("file_data");
                }
            }

            for (k, v) in map.iter_mut() {
                if skip_key == Some(k.as_str()) {
                    continue;
                }
                strip_value(v, state);
            }
        }
        _ => {}
    }
}

fn try_strip_data_uri(s: &str, state: &mut StripState<'_>) -> Option<String> {
    let rest = s.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(";base64,")?;
    if payload.len() < state.min_b64_chars {
        return None;
    }
    let raw = decode_base64_flexible(payload)?;
    let mime = if meta.trim().is_empty() {
        detect_mime_from_magic(&raw)
            .unwrap_or("application/octet-stream")
            .to_string()
    } else {
        meta.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    };
    Some(state.record_media(mime, raw))
}

fn try_strip_heuristic_base64(s: &str, state: &mut StripState<'_>) -> Option<String> {
    let min_len = DEFAULT_HEURISTIC_BASE64_MIN_CHARS.max(state.min_b64_chars);
    if s.len() < min_len {
        return None;
    }
    // 防止 `"x".repeat(100_000)` 等纯文本被误判为 Base64：要求高字符集多样性。
    let mut distinct = [false; 128];
    let mut distinct_count = 0usize;
    for &b in s.as_bytes() {
        if matches!(b, b'\r' | b'\n') {
            continue;
        }
        let valid = b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-');
        if !valid {
            return None;
        }
        let idx = b as usize;
        if !distinct[idx] {
            distinct[idx] = true;
            distinct_count += 1;
        }
    }
    if distinct_count < 32 {
        return None;
    }
    let raw = decode_base64_flexible(s)?;
    if let Some(mime) = detect_mime_from_magic(&raw) {
        return Some(state.record_media(mime.to_string(), raw));
    }
    if looks_binary_payload(&raw) {
        return Some(state.record_media("application/octet-stream".to_string(), raw));
    }
    None
}

fn decode_base64_flexible(input: &str) -> Option<Vec<u8>> {
    let compact: String;
    let slice = if input.bytes().any(|b| b.is_ascii_whitespace()) {
        compact = input
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .map(char::from)
            .collect();
        compact.as_str()
    } else {
        input
    };
    if slice.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(slice)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(slice))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(slice))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(slice))
        .ok()
}

fn looks_binary_payload(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let sample = &raw[..raw.len().min(4096)];
    if sample.contains(&0) {
        return true;
    }
    let non_text = sample
        .iter()
        .filter(|&&b| (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) || b == 0x7f)
        .count();
    non_text * 100 > sample.len() * 15
}

fn detect_mime_from_magic(raw: &[u8]) -> Option<&'static str> {
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if raw.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        Some("image/webp")
    } else if raw.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if raw.starts_with(b"PK\x03\x04") {
        Some("application/zip")
    } else if raw.starts_with(b"\x1f\x8b") {
        Some("application/gzip")
    } else if raw.starts_with(b"ID3")
        || (raw.len() >= 2 && raw[0] == 0xff && (raw[1] & 0xe0) == 0xe0)
    {
        Some("audio/mpeg")
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WAVE" {
        Some("audio/wav")
    } else if raw.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if raw.starts_with(b"fLaC") {
        Some("audio/flac")
    } else if raw.len() >= 12 && &raw[4..8] == b"ftyp" {
        Some("video/mp4")
    } else {
        None
    }
}

fn mime_from_filename(name: &str) -> Option<String> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "zip" => "application/zip",
        _ => return None,
    };
    Some(mime.to_string())
}

/// 拆块后的 LLM JSON 骨架与去重块列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedBody {
    pub skeleton: String,
    pub chunks: Vec<(String, Vec<u8>)>,
}

/// 多轮 LLM 请求 JSON 分块去重（拆分 `messages`/`input`/`tools`/`system` 大元素）。
///
/// 返回 `Some(ChunkedBody)`；未命中可拆块则返回 `None`。
#[must_use]
pub fn deconstruct_llm_chunks(text: &str, min_chunk_bytes: usize) -> Option<ChunkedBody> {
    if text.len() < min_chunk_bytes || !text.trim_start().starts_with('{') {
        return None;
    }
    let mut val: Value = serde_json::from_str(text).ok()?;
    let Value::Object(ref mut obj) = val else {
        return None;
    };
    let mut chunks = Vec::new();
    for key in ["messages", "input", "tools"] {
        if let Some(Value::Array(arr)) = obj.get_mut(key) {
            for elem in arr.iter_mut() {
                try_extract_chunk(elem, min_chunk_bytes, &mut chunks);
            }
        }
    }
    if let Some(sys) = obj.get_mut("system") {
        match sys {
            Value::Array(arr) => {
                for elem in arr.iter_mut() {
                    try_extract_chunk(elem, min_chunk_bytes, &mut chunks);
                }
            }
            other => try_extract_chunk(other, min_chunk_bytes, &mut chunks),
        }
    }
    if chunks.is_empty() {
        return None;
    }
    let skeleton = serde_json::to_string(&val).ok()?;
    Some(ChunkedBody { skeleton, chunks })
}

fn try_extract_chunk(
    slot: &mut Value,
    min_chunk_bytes: usize,
    chunks: &mut Vec<(String, Vec<u8>)>,
) {
    let Ok(raw) = serde_json::to_vec(slot) else {
        return;
    };
    if raw.len() < min_chunk_bytes {
        return;
    }
    let hash = sha256_hex(&raw);
    chunks.push((hash.clone(), raw));
    *slot = serde_json::json!({ CHUNK_MARKER_KEY: hash });
}

/// 从骨架与块加载器重建完整 LLM JSON 文本。
pub fn reconstruct_llm_chunks<F>(skeleton: &str, mut loader: F) -> String
where
    F: FnMut(&str) -> Option<Vec<u8>>,
{
    let Ok(mut val) = serde_json::from_str::<Value>(skeleton) else {
        return skeleton.to_string();
    };
    reconstruct_value(&mut val, &mut loader);
    serde_json::to_string(&val).unwrap_or_else(|_| skeleton.to_string())
}

fn reconstruct_value<F>(val: &mut Value, loader: &mut F)
where
    F: FnMut(&str) -> Option<Vec<u8>>,
{
    match val {
        Value::Object(map) => {
            if map.len() == 1
                && let Some(Value::String(hash)) = map.get(CHUNK_MARKER_KEY)
            {
                let hash = hash.clone();
                if let Some(raw) = loader(&hash)
                    && let Ok(restored) = serde_json::from_slice::<Value>(&raw)
                {
                    *val = restored;
                } else {
                    *val = Value::String(format!("[qioqio:chunk-evicted sha256={hash}]"));
                }
                return;
            }
            for item in map.values_mut() {
                reconstruct_value(item, loader);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                reconstruct_value(item, loader);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_png_bytes(size: usize) -> Vec<u8> {
        let mut raw = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        for i in 0..size {
            raw.push(((i * 37 + 13) % 251) as u8);
        }
        raw
    }

    #[test]
    fn strips_data_uri_and_structured_base64_keeping_surrounding_text() {
        let png = fake_png_bytes(5000);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let body = serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "请看这张截图的错误"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}},
                        {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}}
                    ]
                }
            ]
        });
        let raw_text = body.to_string();
        let res = strip_inline_media(&raw_text, "request", DEFAULT_MIN_BASE64_STRIP_CHARS);
        assert_eq!(res.media.len(), 1, "同图去重为 1 份媒体");
        assert_eq!(res.media[0].mime, "image/png");
        assert_eq!(res.media[0].raw_bytes, png);
        assert!(res.cleaned_text.contains("请看这张截图的错误"));
        assert!(res.cleaned_text.contains("[qioqio:media sha256="));
        assert!(!res.cleaned_text.contains(&b64[..128]));
    }

    #[test]
    fn skips_long_plain_text_without_false_positive() {
        let body = serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "x".repeat(100 * 1024)}]
        })
        .to_string();
        let res = strip_inline_media(&body, "request", DEFAULT_MIN_BASE64_STRIP_CHARS);
        assert!(res.media.is_empty());
        assert_eq!(res.cleaned_text, body);
    }

    #[test]
    fn heuristic_strips_raw_binary_base64_blob() {
        let pdf = {
            let mut v = b"%PDF-1.7\n".to_vec();
            for i in 0..18_000 {
                v.push(((i * 73 + 19) % 256) as u8);
            }
            v
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&pdf);
        let body = serde_json::json!({"document": b64, "prompt": "总结文档"}).to_string();
        let res = strip_inline_media(&body, "request", DEFAULT_MIN_BASE64_STRIP_CHARS);
        assert_eq!(res.media.len(), 1);
        assert_eq!(res.media[0].mime, "application/pdf");
        assert!(res.cleaned_text.contains("总结文档"));
    }

    #[test]
    fn deconstruct_and_reconstruct_llm_chunks_roundtrips_and_dedups() {
        let sys = "system prompt ".repeat(250);
        let msg0 = serde_json::json!({"role": "user", "content": "context ".repeat(400)});
        let msg1 = serde_json::json!({"role": "assistant", "content": "ok"});
        let req = serde_json::json!({
            "model": "claude-sonnet-4",
            "system": sys,
            "messages": [msg0, msg1]
        })
        .to_string();

        let ChunkedBody { skeleton, chunks } =
            deconstruct_llm_chunks(&req, DEFAULT_MIN_CHUNK_BYTES).unwrap();
        assert_eq!(chunks.len(), 2);
        assert!(skeleton.len() < 300);

        let map: std::collections::HashMap<String, Vec<u8>> = chunks.into_iter().collect();
        let restored = reconstruct_llm_chunks(&skeleton, |h| map.get(h).cloned());
        let expected_v: Value = serde_json::from_str(&req).unwrap();
        let restored_v: Value = serde_json::from_str(&restored).unwrap();
        assert_eq!(restored_v, expected_v);
    }
}
