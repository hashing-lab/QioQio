//! Mode B semantic LLM Decoder (`BT-Decoder`) over direct upstream provider calls.
//!
//! Strictly invokes an independent LLM decode call (never rule-based string replacement)
//! directly through `forward_request`, guarded against calling back into QioQio Gateway.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, uri::PathAndQuery};
use http_body_util::BodyExt;
use qioqio_contract::Usage;

use crate::authority::{Authority, is_loopback_host};
use crate::forward::{BoxBody, ForwardSpec, forward_request};
use crate::headers::sanitize_request_headers;
use crate::llm::AdapterKind;
use crate::tls::UpstreamTls;
use crate::upstream::UpstreamConnector;

use super::compiler::{UserLanguage, find_fenced_code_spans, looks_like_babeltele};

const MAX_DECODER_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const DECODER_TIMEOUT: Duration = Duration::from_secs(60);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
         1. Full Information Recovery: Expand all shorthand operators (`!ban:`, `only:`, `if:`, `else:`, `=>`, `<=`, `>=`, `!=`, `|`, `&`, `prio`), abbreviations, and bindings without omitting any condition or constraint.\n\
         2. Exact Fidelity: Preserve ALL numbers, units, formulas, HTTP methods, status codes, file paths, code identifiers, and negations verbatim.\n\
         3. Preserve Code Placeholders Verbatim: Every `__BT_CODE_BLOCK_N__` placeholder MUST appear verbatim in your output in the right place without modifying or unwrapping it.\n\
         4. Zero Hallucination: Do NOT invent facts, assumptions, or unconfirmed details absent from the input. Only treat explicit `[uncertain]` or `NULL` markers as unconfirmed—do NOT treat `if:` conditions as unconfirmed.\n\
         5. Output ONLY the decoded natural-language text with zero `#BT` tags or meta commentary."
    )
}

/// Fenced code-block preservation state so source code never enters the Decoder LLM.
#[derive(Debug, Clone)]
pub struct ProtectedCodeBlocks {
    pub masked_text: String,
    pub blocks: Vec<String>,
}

/// Replace CommonMark fenced code blocks (```` ``` ```` / `~~~`, nested, indented, CRLF, or unclosed)
/// with immutable `__BT_CODE_BLOCK_N__` placeholders.
#[must_use]
pub fn protect_code_blocks(text: &str) -> ProtectedCodeBlocks {
    let spans = find_fenced_code_spans(text);
    if spans.is_empty() {
        return ProtectedCodeBlocks {
            masked_text: text.to_string(),
            blocks: Vec::new(),
        };
    }
    let mut blocks = Vec::with_capacity(spans.len());
    let mut masked = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (s, e) in spans {
        if s >= cursor && e <= text.len() {
            masked.push_str(&text[cursor..s]);
            let idx = blocks.len();
            blocks.push(text[s..e].to_string());
            masked.push_str(&format!("__BT_CODE_BLOCK_{idx}__"));
            cursor = e;
        }
    }
    if cursor < text.len() {
        masked.push_str(&text[cursor..]);
    }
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
    let mut idx = 0usize;
    loop {
        let marker = format!("__BT_CODE_BLOCK_{idx}__");
        if !prose.contains(&marker) {
            break;
        }
        prose = prose.replace(&marker, "");
        idx += 1;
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
    pub reasoning_status: String,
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
    fn decode<'a>(
        &'a self,
        req: DecoderRequest,
    ) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>>;
}

/// Shared direct upstream target configuration derived from the current request (no gateway recursion).
#[derive(Clone)]
pub struct UpstreamLlmTarget {
    pub authority: Authority,
    pub use_tls: bool,
    pub path_and_query: Option<PathAndQuery>,
    pub headers: HeaderMap,
    pub upstream: Arc<UpstreamConnector>,
    pub upstream_tls: Arc<UpstreamTls>,
    pub handshake_timeout: Duration,
    pub local_service_ports: Vec<u16>,
    /// Optional configured non-reasoning model fallback when target model ignores Reasoning OFF.
    pub fallback_non_reasoning_model: Option<String>,
}

/// Backwards-compatible type alias used by MITM and integration tests.
pub type UpstreamDecoderTarget = UpstreamLlmTarget;

impl UpstreamLlmTarget {
    pub fn check_not_gateway_loop(&self) -> Result<(), DecoderError> {
        if is_loopback_host(self.authority.host())
            && self.local_service_ports.contains(&self.authority.port())
        {
            return Err(DecoderError::Unsupported(format!(
                "loop_guard_blocked: refusing recursive internal call to local QioQio port {}",
                self.authority.port()
            )));
        }
        Ok(())
    }
}

/// Shared internal request payload for direct non-streaming LLM helper calls (Compressor / Decoder).
#[derive(Debug, Clone)]
pub struct DirectLlmRequest {
    pub adapter: AdapterKind,
    pub model: String,
    pub system_instruction: String,
    pub user_text: String,
    pub max_tokens: u64,
    pub timeout: Duration,
}

/// Shared result from an internal non-streaming LLM helper call with honest reasoning status.
#[derive(Debug, Clone)]
pub struct DirectLlmResult {
    pub text: String,
    pub usage: Option<Usage>,
    pub duration_ms: u64,
    pub reasoning_status: String,
}

/// Identify models known to operate natively without chain-of-thought reasoning blocks.
#[must_use]
pub fn is_known_non_reasoning_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("gpt-4o")
        || m.starts_with("gpt-4.1")
        || m.starts_with("gpt-4-turbo")
        || m.starts_with("gpt-3.5")
        || m.starts_with("claude-3-5")
        || m.starts_with("claude-3-haiku")
        || m.starts_with("claude-3-opus")
        || m.starts_with("claude-3-sonnet")
        || m == "deepseek-chat"
        || m.starts_with("qwen-turbo")
}

/// Select the preferred non-reasoning model from explicit override, configured fallback, or current model.
#[must_use]
pub fn select_preferred_model(
    request_model: &str,
    explicit_override: Option<&str>,
    fallback_non_reasoning: Option<&str>,
) -> String {
    if let Some(ov) = explicit_override.map(str::trim).filter(|s| !s.is_empty()) {
        return ov.to_string();
    }
    let req_lower = request_model.trim().to_ascii_lowercase();
    let pure_reasoning_only = req_lower.contains("reasoner")
        || req_lower.starts_with("o1")
        || req_lower.starts_with("o3")
        || req_lower.starts_with("o4")
        || req_lower.contains("-r1")
        || req_lower.starts_with("qwq");
    if pure_reasoning_only
        && let Some(fb) = fallback_non_reasoning
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return fb.to_string();
    }
    request_model.to_string()
}

/// Build a native single-turn JSON request with protocol-appropriate Reasoning OFF parameters.
/// Returns `(payload, sent_disable_param)`. Never alters caller-supplied base parameters arbitrarily.
#[must_use]
pub fn build_direct_llm_payload(
    req: &DirectLlmRequest,
    allow_disable_param: bool,
) -> (serde_json::Value, bool) {
    let send_disable = allow_disable_param && !is_known_non_reasoning_model(&req.model);
    let max_tok = req.max_tokens.clamp(128, 4096);
    match req.adapter {
        AdapterKind::AnthropicMessages => {
            let mut obj = serde_json::json!({
                "model": req.model,
                "max_tokens": max_tok,
                "temperature": 0,
                "stream": false,
                "system": req.system_instruction,
                "messages": [
                    { "role": "user", "content": req.user_text }
                ]
            });
            if send_disable && let Some(map) = obj.as_object_mut() {
                map.insert(
                    "thinking".to_string(),
                    serde_json::json!({ "type": "disabled" }),
                );
            }
            (obj, send_disable)
        }
        AdapterKind::OpenAiChat => {
            let mut obj = serde_json::json!({
                "model": req.model,
                "max_tokens": max_tok,
                "temperature": 0,
                "stream": false,
                "messages": [
                    { "role": "system", "content": req.system_instruction },
                    { "role": "user", "content": req.user_text }
                ]
            });
            if send_disable && let Some(map) = obj.as_object_mut() {
                map.insert(
                    "reasoning_effort".to_string(),
                    serde_json::Value::String("none".to_string()),
                );
            }
            (obj, send_disable)
        }
        AdapterKind::OpenAiResponses => {
            let mut obj = serde_json::json!({
                "model": req.model,
                "instructions": req.system_instruction,
                "max_output_tokens": max_tok,
                "input": [
                    { "role": "user", "content": req.user_text }
                ],
                "stream": false
            });
            if send_disable && let Some(map) = obj.as_object_mut() {
                map.insert(
                    "reasoning".to_string(),
                    serde_json::json!({ "effort": "none" }),
                );
            }
            (obj, send_disable)
        }
        AdapterKind::Gemini => {
            let obj = serde_json::json!({
                "systemInstruction": {
                    "parts": [{ "text": req.system_instruction }]
                },
                "contents": [{
                    "role": "user",
                    "parts": [{ "text": req.user_text }]
                }],
                "generationConfig": {
                    "temperature": 0,
                    "maxOutputTokens": max_tok
                }
            });
            (obj, false)
        }
    }
}

/// Inspect actual upstream response JSON to determine whether hidden/visible reasoning occurred.
#[must_use]
pub fn response_has_reasoning_trace(adapter: AdapterKind, json: &serde_json::Value) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => {
            let has_block = json
                .get("content")
                .and_then(|c| c.as_array())
                .is_some_and(|blocks| {
                    blocks.iter().any(|b| {
                        let btype = b.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        (btype == "thinking" || btype == "redacted_thinking")
                            && b.get("thinking")
                                .and_then(|v| v.as_str())
                                .is_none_or(|t| !t.trim().is_empty())
                    })
                });
            let thinking_tokens = json
                .get("usage")
                .and_then(|u| u.get("thinking_tokens"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            has_block || thinking_tokens > 0
        }
        AdapterKind::OpenAiChat => {
            let msg = json
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|a| a.first())
                .and_then(|c| c.get("message"));
            let has_rc = msg
                .and_then(|m| m.get("reasoning_content").or_else(|| m.get("reasoning")))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            let rtok = json
                .get("usage")
                .and_then(|u| u.get("completion_tokens_details"))
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            has_rc || rtok > 0
        }
        AdapterKind::OpenAiResponses => {
            let has_item = json
                .get("output")
                .and_then(|o| o.as_array())
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|it| it.get("type").and_then(|v| v.as_str()) == Some("reasoning"))
                });
            let rtok = json
                .get("usage")
                .and_then(|u| u.get("output_tokens_details"))
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            has_item || rtok > 0
        }
        AdapterKind::Gemini => {
            let rtok = json
                .get("usageMetadata")
                .and_then(|u| u.get("thoughtsTokenCount"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            rtok > 0
        }
    }
}

async fn post_direct_json(
    target: &UpstreamLlmTarget,
    payload: &serde_json::Value,
    timeout: Duration,
) -> Result<(StatusCode, Vec<u8>), DecoderError> {
    let body_bytes = Bytes::from(
        serde_json::to_vec(payload).map_err(|err| DecoderError::Protocol(err.to_string()))?,
    );
    let mut headers = target.headers.clone();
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
    let body = crate::forward::full_body(body_bytes);
    let spec = ForwardSpec {
        method: Method::POST,
        path_and_query: target.path_and_query.as_ref(),
        headers,
        body,
        authority: &target.authority,
        use_tls: target.use_tls,
        upstream: &target.upstream,
        tls: Some(&target.upstream_tls),
        handshake_timeout: target.handshake_timeout,
    };
    let response = tokio::time::timeout(timeout, forward_request(spec))
        .await
        .map_err(|_| DecoderError::Transport("direct llm request timed out".into()))?
        .map_err(|err| DecoderError::Transport(err.detail()))?;
    let status = response.status();
    let collected = tokio::time::timeout(
        timeout,
        collect_bounded_body(response.into_body(), MAX_DECODER_RESPONSE_BYTES),
    )
    .await
    .map_err(|_| DecoderError::Transport("direct llm response body timed out".into()))??;
    Ok((status, collected))
}

/// Shared non-streaming direct upstream LLM caller used by both Decoder and LLM Compressor.
///
/// Enforces Gateway loop guard, protocol-native Reasoning OFF with 400/422 compatibility retry,
/// and honest verification of whether reasoning/thinking actually ran.
pub async fn invoke_direct_llm(
    target: &UpstreamLlmTarget,
    req: DirectLlmRequest,
) -> Result<DirectLlmResult, DecoderError> {
    target.check_not_gateway_loop()?;
    if req.model.trim().is_empty() {
        return Err(DecoderError::Unsupported(
            "missing model name for direct upstream call".into(),
        ));
    }

    let started = Instant::now();
    let (payload, mut sent_disable) = build_direct_llm_payload(&req, true);
    let (mut status, mut collected) = post_direct_json(target, &payload, req.timeout).await?;

    let mut fallback_retried = false;
    if sent_disable
        && matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        )
    {
        let (retry_payload, _) = build_direct_llm_payload(&req, false);
        sent_disable = false;
        fallback_retried = true;
        let retried = post_direct_json(target, &retry_payload, req.timeout).await?;
        status = retried.0;
        collected = retried.1;
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    if !status.is_success() {
        return Err(DecoderError::UpstreamStatus(status.as_u16()));
    }
    let json: serde_json::Value = serde_json::from_slice(&collected).map_err(|err| {
        DecoderError::Protocol(format!("invalid JSON from direct upstream: {err}"))
    })?;
    let text = extract_decoded_text(req.adapter, &json)?;
    let usage = req.adapter.parse_usage_json(&json);

    let has_reasoning = response_has_reasoning_trace(req.adapter, &json);
    let reasoning_status = if has_reasoning {
        "ignored_still_thinking".to_string()
    } else if fallback_retried {
        "unsupported_fallback_default".to_string()
    } else if sent_disable {
        "disabled_param".to_string()
    } else {
        "non_reasoning_model".to_string()
    };

    Ok(DirectLlmResult {
        text,
        usage,
        duration_ms,
        reasoning_status,
    })
}

/// Direct upstream provider LLM Decoder implementation.
pub struct UpstreamDecoderTransport {
    target: UpstreamLlmTarget,
}

impl UpstreamDecoderTransport {
    #[must_use]
    pub fn new(target: UpstreamLlmTarget) -> Self {
        Self { target }
    }
}

impl DecoderTransport for UpstreamDecoderTransport {
    fn decode<'a>(
        &'a self,
        req: DecoderRequest,
    ) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>> {
        Box::pin(async move {
            let model = select_preferred_model(
                &req.model,
                None,
                self.target.fallback_non_reasoning_model.as_deref(),
            );
            let est_in = super::compiler::estimate_tokens(&req.masked_babeltele_text);
            let bounded_max = (est_in.saturating_mul(3).saturating_add(128)).clamp(256, 2048);
            let sys = bt_decoder_system_prompt(req.target_language);
            let res = invoke_direct_llm(
                &self.target,
                DirectLlmRequest {
                    adapter: req.adapter,
                    model,
                    system_instruction: sys,
                    user_text: req.masked_babeltele_text,
                    max_tokens: bounded_max,
                    timeout: DECODER_TIMEOUT,
                },
            )
            .await?;
            Ok(DecoderResponse {
                decoded_text: res.text,
                usage: res.usage,
                duration_ms: res.duration_ms,
                reasoning_status: res.reasoning_status,
            })
        })
    }
}

async fn collect_bounded_body(
    mut body: BoxBody,
    max_bytes: usize,
) -> Result<Vec<u8>, DecoderError> {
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
        AdapterKind::Gemini => json
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|c0| c0.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default(),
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
        AdapterKind::OpenAiChat | AdapterKind::OpenAiResponses | AdapterKind::Gemini => {
            serde_json::json!({
                "error": {
                    "message": format!("qioqio experimental BabelTele decoder failed: {detail}"),
                    "type": "gateway_decoder_error",
                    "code": "babeltele_decoder_failed"
                }
            })
        }
    };
    let bytes = Bytes::from(serde_json::to_vec(&payload).unwrap_or_default());
    http::Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CONNECTION, "close")
        .body(crate::forward::full_body(bytes))
        .expect("static error response")
}

/// Deterministic mock Decoder transport for unit & integration tests (zero network).
#[derive(Debug, Clone)]
pub struct MockDecoderTransport {
    pub outcome: Result<(String, Option<Usage>, u64, String), DecoderError>,
}

impl MockDecoderTransport {
    #[must_use]
    pub fn ok(
        decoded_text: impl Into<String>,
        tokens_in: u64,
        tokens_out: u64,
        duration_ms: u64,
    ) -> Self {
        Self::ok_with_reasoning(
            decoded_text,
            tokens_in,
            tokens_out,
            duration_ms,
            "disabled_param",
        )
    }

    #[must_use]
    pub fn ok_with_reasoning(
        decoded_text: impl Into<String>,
        tokens_in: u64,
        tokens_out: u64,
        duration_ms: u64,
        reasoning_status: impl Into<String>,
    ) -> Self {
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
                reasoning_status.into(),
            )),
        }
    }

    #[must_use]
    pub fn fail(err: DecoderError) -> Self {
        Self { outcome: Err(err) }
    }
}

impl DecoderTransport for MockDecoderTransport {
    fn decode<'a>(
        &'a self,
        _req: DecoderRequest,
    ) -> BoxFuture<'a, Result<DecoderResponse, DecoderError>> {
        let outcome = self.outcome.clone();
        Box::pin(async move {
            let (decoded_text, usage, duration_ms, reasoning_status) = outcome?;
            Ok(DecoderResponse {
                decoded_text,
                usage,
                duration_ms,
                reasoning_status,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_blocks_are_protected_and_restored_verbatim() {
        let input =
            "#BT[@out=zh-CN] only:GET=>retry\n```rust\npub fn f() -> u64 { 500 }\n```\n!ban:jitter";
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

        // Nested 4-backtick block containing inner 3-backtick fence, plus tilde fence + CRLF + unclosed tail.
        let complex = concat!(
            "#BT[@out=zh-CN] only:GET\r\n",
            "````markdown\r\n",
            "示例：\r\n",
            "```rust\r\n",
            "fn inner() {}\r\n",
            "```\r\n",
            "````\r\n",
            "中间文本\r\n",
            "  ~~~yaml\r\n  port: 8080\r\n  ~~~\r\n",
            "!ban:POST\n",
            "```ts\nlet truncated = 1;"
        );
        let complex_prot = protect_code_blocks(complex);
        assert_eq!(complex_prot.blocks.len(), 3, "{:?}", complex_prot.blocks);
        assert!(!complex_prot.masked_text.contains("fn inner()"));
        assert!(!complex_prot.masked_text.contains("port: 8080"));
        assert!(!complex_prot.masked_text.contains("let truncated"));
        let restored_complex =
            restore_code_blocks(&complex_prot.masked_text, &complex_prot).unwrap();
        assert_eq!(restored_complex, complex);
    }

    #[test]
    fn skip_detection_catches_non_bt_json_and_pure_code() {
        assert_eq!(
            should_skip_decode("普通自然语言回答。"),
            Some("not_babeltele_response")
        );
        assert_eq!(
            should_skip_decode(r#"{"ok":true}"#),
            Some("structured_json_response")
        );
        assert_eq!(
            should_skip_decode("__BT_CODE_BLOCK_0__"),
            Some("pure_code_response")
        );
        assert_eq!(should_skip_decode("#BT[@out=zh-CN] only:GET=>retry"), None);
    }

    #[tokio::test]
    async fn loop_guard_rejects_local_gateway_ports() {
        let target = UpstreamLlmTarget {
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
            fallback_non_reasoning_model: None,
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

    #[test]
    fn reasoning_off_payload_adapts_to_provider_and_detects_traces() {
        let req = DirectLlmRequest {
            adapter: AdapterKind::AnthropicMessages,
            model: "claude-sonnet-4".into(),
            system_instruction: "sys".into(),
            user_text: "hi".into(),
            max_tokens: 512,
            timeout: Duration::from_secs(10),
        };
        let (anth_payload, sent) = build_direct_llm_payload(&req, true);
        assert!(sent);
        assert_eq!(anth_payload["thinking"]["type"], "disabled");

        let mut oai_req = req.clone();
        oai_req.adapter = AdapterKind::OpenAiChat;
        oai_req.model = "o3-mini".into();
        let (oai_payload, sent_oai) = build_direct_llm_payload(&oai_req, true);
        assert!(sent_oai);
        assert_eq!(oai_payload["reasoning_effort"], "none");

        let mut resp_req = req.clone();
        resp_req.adapter = AdapterKind::OpenAiResponses;
        resp_req.model = "gpt-5".into();
        let (resp_payload, sent_resp) = build_direct_llm_payload(&resp_req, true);
        assert!(sent_resp);
        assert_eq!(resp_payload["reasoning"]["effort"], "none");

        // Non-reasoning model omits disable param cleanly.
        let mut gpt4o = oai_req.clone();
        gpt4o.model = "gpt-4o".into();
        let (gpt4o_payload, sent_4o) = build_direct_llm_payload(&gpt4o, true);
        assert!(!sent_4o);
        assert!(gpt4o_payload.get("reasoning_effort").is_none());

        // Honest trace detection on Anthropic and OpenAI responses.
        assert!(response_has_reasoning_trace(
            AdapterKind::AnthropicMessages,
            &serde_json::json!({"content": [{"type": "thinking", "thinking": "hidden"}, {"type": "text", "text": "ok"}]})
        ));
        assert!(!response_has_reasoning_trace(
            AdapterKind::AnthropicMessages,
            &serde_json::json!({"content": [{"type": "text", "text": "ok"}]})
        ));
        assert!(response_has_reasoning_trace(
            AdapterKind::OpenAiChat,
            &serde_json::json!({"choices": [{"message": {"content": "ok", "reasoning_content": "thought"}}]})
        ));
    }
}
