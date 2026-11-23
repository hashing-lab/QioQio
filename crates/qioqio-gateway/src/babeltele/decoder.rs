//! Mode B semantic LLM Decoder (`BT-Decoder`) over direct upstream provider calls.
//!
//! Strictly invokes an independent LLM decode call (never rule-based string replacement)
//! directly through `forward_request`, guarded against calling back into QioQio Gateway.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, uri::PathAndQuery};
use http_body_util::{BodyExt, Full};
use qioqio_contract::Usage;
use regex::Regex;

use crate::authority::{Authority, is_loopback_host};
use crate::forward::{BoxBody, ForwardSpec, forward_request};
use crate::headers::sanitize_request_headers;
use crate::llm::AdapterKind;
use crate::tls::UpstreamTls;
use crate::upstream::UpstreamConnector;

use super::compiler::{UserLanguage, looks_like_babeltele};

const MAX_DECODER_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const DECODER_TIMEOUT: Duration = Duration::from_secs(60);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

static RE_FENCED_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```[^\n]*\n.*?\n```").expect("fenced block regex"));

/// Build the `BT-Decoder` system instruction grounded in `07-canonical-instruction-set.md §7.6`.
#[must_use]
pub fn bt_decoder_system_prompt(lang: UserLanguage) -> String {
    let target_lang = match lang {
        UserLanguage::ZhCn => "fluent, accurate Simplified Chinese (zh-CN)",
        UserLanguage::EnUs => "fluent, accurate English (en-US)",
    };
    format!(
        "# Role: BabelTele Lossless Decoder (BT-Decoder)\n\
         Task: Decode the input BabelTele (`#BT`) shorthand representation losslessly into {target_lang}.\n\
         Strict Decoding Rules:\n\
         1. Full Information Recovery: Expand all shorthand operators (`!ban:`, `only:`, `?`, `=>`, `<=`, `>=`, `!=`, `|`, `&`, `prio`), abbreviations, and bindings without omitting any condition or constraint.\n\
         2. Exact Fidelity: Preserve ALL numbers, units, formulas, HTTP methods, status codes, file paths, code identifiers, and negations verbatim.\n\
         3. Preserve Code Placeholders Verbatim: Every `__BT_CODE_BLOCK_N__` placeholder MUST appear verbatim in your output in the right place without modifying or unwrapping it.\n\
         4. Zero Hallucination: Do NOT invent facts, assumptions, or unconfirmed details absent from the input. Preserve uncertain markers (`?` / `NULL`) honestly.\n\
         5. Output ONLY the decoded natural-language text with zero `#BT` tags or meta commentary."
    )
}

/// Fenced code-block preservation state so source code never enters the Decoder LLM.
#[derive(Debug, Clone)]
pub struct ProtectedCodeBlocks {
    pub masked_text: String,
    pub blocks: Vec<String>,
}

/// Replace fenced markdown code blocks with immutable `__BT_CODE_BLOCK_N__` placeholders.
#[must_use]
pub fn protect_code_blocks(text: &str) -> ProtectedCodeBlocks {
    let mut blocks = Vec::new();
    let masked = RE_FENCED_BLOCK
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let idx = blocks.len();
            blocks.push(caps[0].to_string());
            format!("__BT_CODE_BLOCK_{idx}__")
        })
        .into_owned();
    ProtectedCodeBlocks {
        masked_text: masked,
        blocks,
    }
}

/// Restore original fenced code blocks verbatim; fails if any placeholder was lost or altered.
///
/// # Errors
/// Returns `DecoderError::IntegrityFailed` if any placeholder is missing in the decoded output.
pub fn restore_code_blocks(
    decoded: &str,
    protected: &ProtectedCodeBlocks,
) -> Result<String, DecoderError> {
    let mut out = decoded.to_string();
    for (idx, block) in protected.blocks.iter().enumerate() {
        let placeholder = format!("__BT_CODE_BLOCK_{idx}__");
        if !out.contains(&placeholder) {
            return Err(DecoderError::IntegrityFailed(format!(
                "decoder dropped or altered code placeholder {placeholder}"
            )));
        }
        out = out.replacen(&placeholder, block, 1);
    }
    Ok(out)
}

/// Determine whether a masked assistant text should be decoded or safely skipped.
#[must_use]
pub fn should_skip_decode(masked_text: &str) -> Option<&'static str> {
    let trimmed = masked_text.trim();
    if trimmed.is_empty() {
        return Some("empty_text");
    }
    // Strip placeholders when checking whether prose outside code blocks is JSON or BabelTele.
    let mut prose = trimmed.to_string();
    for idx in 0..64 {
        let marker = format!("__BT_CODE_BLOCK_{idx}__");
        if !prose.contains(&marker) {
            break;
        }
        prose = prose.replace(&marker, "");
    }
    let prose_trimmed = prose.trim();
    if prose_trimmed.is_empty() {
        return Some("pure_code_response");
    }
    if ((prose_trimmed.starts_with('{') && prose_trimmed.ends_with('}'))
        || (prose_trimmed.starts_with('[') && prose_trimmed.ends_with(']')))
        && serde_json::from_str::<serde_json::Value>(prose_trimmed).is_ok()
    {
        return Some("structured_json_response");
    }
    if !looks_like_babeltele(trimmed) {
        return Some("not_babeltele_response");
    }
    None
}

/// Request sent to the Decoder LLM.
#[derive(Debug, Clone)]
pub struct DecoderRequest {
    pub adapter: AdapterKind,
    pub model: String,
    pub target_language: UserLanguage,
    pub masked_babeltele_text: String,
}

/// Result returned by the Decoder LLM.
#[derive(Debug, Clone)]
pub struct DecoderResponse {
    pub decoded_text: String,
    pub usage: Option<Usage>,
    pub duration_ms: u64,
}

/// Explicit Decoder failure modes (never silently leaks raw `#BT` as natural language).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecoderError {
    #[error("decoder unsupported for current provider/route: {0}")]
    Unsupported(String),
    #[error("decoder upstream returned HTTP {0}")]
    UpstreamStatus(u16),
    #[error("decoder transport error: {0}")]
    Transport(String),
    #[error("decoder response protocol parse error: {0}")]
    Protocol(String),
    #[error("decoder output integrity check failed: {0}")]
    IntegrityFailed(String),
}

impl DecoderError {
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }

    #[must_use]
    pub fn status_tag(&self) -> &'static str {
        if self.is_unsupported() {
            "unsupported"
        } else {
            "failed"
        }
    }
}

/// Pluggable Decoder transport abstraction (real direct upstream vs mock in tests).
pub trait DecoderTransport: Send + Sync {
    fn decode<'a>(&'a self, req: DecoderRequest) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>>;
}

/// Direct upstream target configuration derived from the current request (no gateway recursion).
#[derive(Clone)]
pub struct UpstreamDecoderTarget {
    pub authority: Authority,
    pub use_tls: bool,
    pub path_and_query: Option<PathAndQuery>,
    pub headers: HeaderMap,
    pub upstream: Arc<UpstreamConnector>,
    pub upstream_tls: Arc<UpstreamTls>,
    pub handshake_timeout: Duration,
    pub local_service_ports: Vec<u16>,
}

impl UpstreamDecoderTarget {
    fn check_not_gateway_loop(&self) -> Result<(), DecoderError> {
        if is_loopback_host(self.authority.host())
            && self.local_service_ports.contains(&self.authority.port())
        {
            return Err(DecoderError::Unsupported(format!(
                "loop_guard_blocked: refusing recursive decoder call to local QioQio port {}",
                self.authority.port()
            )));
        }
        Ok(())
    }
}

/// Direct upstream provider LLM Decoder implementation.
pub struct UpstreamDecoderTransport {
    target: UpstreamDecoderTarget,
}

impl UpstreamDecoderTransport {
    #[must_use]
    pub fn new(target: UpstreamDecoderTarget) -> Self {
        Self { target }
    }
}

impl DecoderTransport for UpstreamDecoderTransport {
    fn decode<'a>(&'a self, req: DecoderRequest) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>> {
        Box::pin(async move {
            self.target.check_not_gateway_loop()?;
            if req.model.trim().is_empty() {
                return Err(DecoderError::Unsupported(
                    "missing model name for direct decoder call".into(),
                ));
            }
            let sys = bt_decoder_system_prompt(req.target_language);
            let payload = match req.adapter {
                AdapterKind::AnthropicMessages => serde_json::json!({
                    "model": req.model,
                    "max_tokens": 4096,
                    "temperature": 0,
                    "stream": false,
                    "system": sys,
                    "messages": [
                        { "role": "user", "content": req.masked_babeltele_text }
                    ]
                }),
                AdapterKind::OpenAiChat => serde_json::json!({
                    "model": req.model,
                    "temperature": 0,
                    "stream": false,
                    "messages": [
                        { "role": "system", "content": sys },
                        { "role": "user", "content": req.masked_babeltele_text }
                    ]
                }),
                AdapterKind::OpenAiResponses => serde_json::json!({
                    "model": req.model,
                    "instructions": sys,
                    "input": [
                        { "role": "user", "content": req.masked_babeltele_text }
                    ],
                    "stream": false
                }),
            };
            let body_bytes = Bytes::from(
                serde_json::to_vec(&payload)
                    .map_err(|err| DecoderError::Protocol(err.to_string()))?,
            );
            let mut headers = self.target.headers.clone();
            sanitize_request_headers(&mut headers);
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            headers.insert(
                http::header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
            if let Ok(val) = HeaderValue::from_str(&body_bytes.len().to_string()) {
                headers.insert(http::header::CONTENT_LENGTH, val);
            }
            let body = Full::new(body_bytes)
                .map_err(|err| Box::new(err) as crate::forward::BoxError)
                .boxed_unsync();
            let spec = ForwardSpec {
                method: Method::POST,
                path_and_query: self.target.path_and_query.as_ref(),
                headers,
                body,
                authority: &self.target.authority,
                use_tls: self.target.use_tls,
                upstream: &self.target.upstream,
                tls: Some(&self.target.upstream_tls),
                handshake_timeout: self.target.handshake_timeout,
            };

            let started = Instant::now();
            let response = tokio::time::timeout(DECODER_TIMEOUT, forward_request(spec))
                .await
                .map_err(|_| DecoderError::Transport("decoder request timed out".into()))?
                .map_err(|err| DecoderError::Transport(err.detail()))?;

            let status = response.status();
            let collected = tokio::time::timeout(
                DECODER_TIMEOUT,
                collect_bounded_body(response.into_body(), MAX_DECODER_RESPONSE_BYTES),
            )
            .await
            .map_err(|_| DecoderError::Transport("decoder response body timed out".into()))??;

            let duration_ms = started.elapsed().as_millis() as u64;
            if !status.is_success() {
                return Err(DecoderError::UpstreamStatus(status.as_u16()));
            }
            let json: serde_json::Value = serde_json::from_slice(&collected)
                .map_err(|err| DecoderError::Protocol(format!("invalid JSON from decoder: {err}")))?;
            let text = extract_decoded_text(req.adapter, &json)?;
            let usage = req.adapter.parse_usage_json(&json);
            Ok(DecoderResponse {
                decoded_text: text,
                usage,
                duration_ms,
            })
        })
    }
}

async fn collect_bounded_body(mut body: BoxBody, max_bytes: usize) -> Result<Vec<u8>, DecoderError> {
    let mut buf = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|err| DecoderError::Transport(err.to_string()))?;
        if let Some(data) = frame.data_ref() {
            if buf.len().saturating_add(data.len()) > max_bytes {
                return Err(DecoderError::Protocol(
                    "decoder response exceeded 4 MiB limit".into(),
                ));
            }
            buf.extend_from_slice(data);
        }
    }
    Ok(buf)
}

fn extract_decoded_text(
    adapter: AdapterKind,
    json: &serde_json::Value,
) -> Result<String, DecoderError> {
    let text = match adapter {
        AdapterKind::AnthropicMessages => json
            .get("content")
            .and_then(|c| c.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default(),
        AdapterKind::OpenAiChat => json
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        AdapterKind::OpenAiResponses => json
            .get("output_text")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                json.get("output")
                    .and_then(|o| o.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter(|item| {
                                item.get("type").and_then(|v| v.as_str()) == Some("message")
                            })
                            .flat_map(|item| {
                                item.get("content")
                                    .and_then(|c| c.as_array())
                                    .into_iter()
                                    .flatten()
                            })
                            .filter(|part| {
                                part.get("type").and_then(|v| v.as_str()) == Some("output_text")
                            })
                            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .unwrap_or_default()
            }),
    };
    if text.trim().is_empty() {
        return Err(DecoderError::Protocol(
            "decoder returned empty text content".into(),
        ));
    }
    Ok(text)
}

/// Build an explicit native API 502 error response when Mode B Decoder fails.
/// Guarantees raw `#BT` shorthand is NEVER silently returned as natural language.
#[must_use]
pub fn decoder_failure_response(adapter: AdapterKind, detail: &str) -> http::Response<BoxBody> {
    let payload = match adapter {
        AdapterKind::AnthropicMessages => serde_json::json!({
            "type": "error",
            "error": {
                "type": "api_error",
                "message": format!("qioqio experimental BabelTele decoder failed: {detail}")
            }
        }),
        AdapterKind::OpenAiChat | AdapterKind::OpenAiResponses => serde_json::json!({
            "error": {
                "message": format!("qioqio experimental BabelTele decoder failed: {detail}"),
                "type": "gateway_decoder_error",
                "code": "babeltele_decoder_failed"
            }
        }),
    };
    let bytes = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
    http::Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CONNECTION, "close")
        .body(
            Full::new(bytes)
                .map_err(|err| Box::new(err) as crate::forward::BoxError)
                .boxed_unsync(),
        )
        .expect("static error response")
}

/// Deterministic mock Decoder transport for unit & integration tests (zero network).
#[derive(Debug, Clone)]
pub struct MockDecoderTransport {
    pub outcome: Result<(String, Option<Usage>, u64), DecoderError>,
}

impl MockDecoderTransport {
    #[must_use]
    pub fn ok(decoded_text: impl Into<String>, tokens_in: u64, tokens_out: u64, duration_ms: u64) -> Self {
        Self {
            outcome: Ok((
                decoded_text.into(),
                Some(Usage::counts(
                    tokens_in,
                    tokens_out,
                    0,
                    qioqio_contract::UsageQuality::Upstream,
                )),
                duration_ms,
            )),
        }
    }

    #[must_use]
    pub fn fail(err: DecoderError) -> Self {
        Self { outcome: Err(err) }
    }
}

impl DecoderTransport for MockDecoderTransport {
    fn decode<'a>(&'a self, _req: DecoderRequest) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>> {
        let outcome = self.outcome.clone();
        Box::pin(async move {
            let (decoded_text, usage, duration_ms) = outcome?;
            Ok(DecoderResponse {
                decoded_text,
                usage,
                duration_ms,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_blocks_are_protected_and_restored_verbatim() {
        let input = "#BT[@out=zh-CN] only:GET=>retry\n```rust\npub fn f() -> u64 { 500 }\n```\n!ban:jitter";
        let protected = protect_code_blocks(input);
        assert_eq!(protected.blocks.len(), 1);
        assert!(!protected.masked_text.contains("pub fn f()"));
        assert!(protected.masked_text.contains("__BT_CODE_BLOCK_0__"));

        let decoded = "仅允许 GET 重试。\n__BT_CODE_BLOCK_0__\n不使用抖动。";
        let restored = restore_code_blocks(decoded, &protected).unwrap();
        assert!(restored.contains("```rust\npub fn f() -> u64 { 500 }\n```"));

        let broken = "仅允许 GET 重试，代码已丢。";
        assert!(matches!(
            restore_code_blocks(broken, &protected),
            Err(DecoderError::IntegrityFailed(_))
        ));
    }

    #[test]
    fn skip_detection_catches_non_bt_json_and_pure_code() {
        assert_eq!(should_skip_decode("普通自然语言回答。"), Some("not_babeltele_response"));
        assert_eq!(should_skip_decode(r#"{"ok":true}"#), Some("structured_json_response"));
        assert_eq!(
            should_skip_decode("__BT_CODE_BLOCK_0__"),
            Some("pure_code_response")
        );
        assert_eq!(should_skip_decode("#BT[@out=zh-CN] only:GET=>retry"), None);
    }

    #[tokio::test]
    async fn loop_guard_rejects_local_gateway_ports() {
        let target = UpstreamDecoderTarget {
            authority: Authority::from_parts("127.0.0.1", 18080).unwrap(),
            use_tls: false,
            path_and_query: None,
            headers: HeaderMap::new(),
            upstream: Arc::new(UpstreamConnector::new(
                crate::config::UpstreamRoute::Direct,
                Duration::from_secs(1),
            )),
            upstream_tls: Arc::new(UpstreamTls::new(&[]).unwrap()),
            handshake_timeout: Duration::from_secs(1),
            local_service_ports: vec![18080, 18081, 8787, 18082, 18083],
        };
        let transport = UpstreamDecoderTransport::new(target);
        let err = transport
            .decode(DecoderRequest {
                adapter: AdapterKind::AnthropicMessages,
                model: "m".into(),
                target_language: UserLanguage::ZhCn,
                masked_babeltele_text: "#BT ok".into(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, DecoderError::Unsupported(_)));
    }
}
