use std::time::Duration;

use qioqio_core::CoreError;

use crate::output_ceiling::{RejectionFacts, truncated_tool_calls, usage_from_body};

/// Marker prefix appended to transient [`CoreError::Model`] errors when the upstream HTTP
/// response carried a `Retry-After` or `retry-after-ms` header so downstream retry layers
/// can honor provider-requested backoff delays across the frozen `CoreError` boundary.
pub const RETRY_AFTER_MS_TAG_PREFIX: &str = "[retry_after_ms:";

const MAX_RETRY_AFTER_HINT_MS: u64 = 120_000;

fn parse_retry_after_header_value(raw: &str, is_ms: bool) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: f64 = trimmed.parse().ok()?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return None;
    }
    let ms = if is_ms {
        parsed.ceil()
    } else {
        (parsed * 1_000.0).ceil()
    };
    if !ms.is_finite() || ms <= 0.0 {
        return None;
    }
    let capped = ms.min(MAX_RETRY_AFTER_HINT_MS as f64) as u64;
    (capped > 0).then_some(capped)
}

fn extract_retry_after_ms(err: &genai::Error) -> Option<u64> {
    let headers = err.headers().or_else(|| {
        if let genai::Error::WebStream { error, .. } = err {
            error
                .downcast_ref::<genai::Error>()
                .and_then(genai::Error::headers)
        } else {
            None
        }
    })?;
    if let Some(val) = headers.get("retry-after-ms").and_then(|v| v.to_str().ok())
        && let Some(ms) = parse_retry_after_header_value(val, true)
    {
        return Some(ms);
    }
    if let Some(val) = headers.get("retry-after").and_then(|v| v.to_str().ok())
        && let Some(ms) = parse_retry_after_header_value(val, false)
    {
        return Some(ms);
    }
    None
}

/// Extracts an upstream `Retry-After` delay encoded in a [`CoreError::Model`] via
/// [`RETRY_AFTER_MS_TAG_PREFIX`].
pub fn parse_retry_after_hint(err: &CoreError) -> Option<Duration> {
    let CoreError::Model(msg) = err else {
        return None;
    };
    let start = msg.find(RETRY_AFTER_MS_TAG_PREFIX)? + RETRY_AFTER_MS_TAG_PREFIX.len();
    let rest = &msg[start..];
    let end = rest.find(']')?;
    let ms = rest[..end].trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms.min(MAX_RETRY_AFTER_HINT_MS)))
}

fn attach_retry_after_hint(err: CoreError, retry_after_ms: Option<u64>) -> CoreError {
    let Some(ms) = retry_after_ms.filter(|&ms| ms > 0) else {
        return err;
    };
    if !crate::failover::is_transient_error(&err) {
        return err;
    }
    match err {
        CoreError::Model(msg) => CoreError::Model(format!("{msg} {RETRY_AFTER_MS_TAG_PREFIX}{ms}]")),
        other => other,
    }
}

fn extract_http_status_code(err: &genai::Error) -> Option<u16> {
    if let Some(status) = err.status() {
        return Some(status.as_u16());
    }
    if let genai::Error::WebStream { error, cause, .. } = err {
        if let Some(inner) = error.downcast_ref::<genai::Error>()
            && let Some(status) = inner.status()
        {
            return Some(status.as_u16());
        }
        if let Some(status_line) = cause.lines().find_map(|line| line.strip_prefix("Status:"))
            && let Some(code_str) = status_line.split_whitespace().next()
            && let Ok(code) = code_str.parse::<u16>()
        {
            return Some(code);
        }
    }
    None
}

/// Marker prefix for content-policy / sensitive-word / moderation rejections. Unlike
/// `[permanent:...]`, this class is a prompt-payload problem: the provider node itself is
/// healthy, so the failover pool must not cool it down.
pub const POLICY_ERROR_TAG: &str = "[policy:content_filter]";

/// Marker prefix for natural-language soft refusals classified on an HTTP-200 completion.
pub const SOFT_REFUSAL_ERROR_TAG: &str = "[policy:soft_refusal]";

/// Marker prefix emitted when refusal retry and cross-model degradation exhaust every
/// eligible candidate without obtaining a non-refusal completion.
pub const REFUSAL_EXHAUSTED_TAG: &str = "[policy:refusal_exhausted]";

/// Marker prefix for single-tier auth, balance/quota, or model-capability rejections
/// (e.g. HTTP 401/402/403 or provider-specific thinking parameter 400). These failures are
/// tied to a specific tier's credentials/model rather than the user prompt, so multi-tier
/// failover pools with tier-rejection failover enabled can fall through to the next tier.
pub const TIER_REJECTION_TAG_PREFIX: &str = "[tier:";

/// Returns `true` when an HTTP 400 body looks like a provider-specific thinking/reasoning
/// parameter compatibility error (e.g. GLM/Anthropic thinking budget constraint) rather than
/// an ordinary malformed prompt.
fn looks_like_thinking_param_rejection(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let en_match = lower.contains("thinking")
        && (lower.contains("budget_tokens")
            || lower.contains("unsupported")
            || lower.contains("not supported")
            || lower.contains("invalid")
            || lower.contains("disable")
            || lower.contains("must be")
            || lower.contains("cannot be"));
    let zh_match = body.contains("思考")
        && (body.contains("不支持") || body.contains("请使用") || body.contains("无效"));
    en_match || zh_match
}

/// Returns `true` when a client-error (400/403/422) response body looks like a content
/// policy / sensitive-word / moderation rejection rather than a malformed request.
fn looks_like_policy_rejection(status: u16, body: &str) -> bool {
    if !matches!(status, 400 | 403 | 422) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("content_filter")
        || lower.contains("content filter")
        || lower.contains("content policy")
        || lower.contains("moderation")
        || lower.contains("prohibited")
        || lower.contains("sensitive word")
        || lower.contains("sensitive content")
        || lower.contains("prompt blocked")
        || body.contains("敏感")
        || body.contains("违规")
        // GLM/Zhipu content-violation error code
        || lower.contains("\"code\": \"1301\"")
        || lower.contains("\"code\":\"1301\"")
        || lower.contains("code=1301")
}

/// Matches an ASCII alphabetic token (`rpm`, `tpm`, `qps`) when neither adjacent byte is
/// an ASCII letter, avoiding false positives inside longer words while still matching forms
/// such as `100rpm`, `rpm_limit`, `RPM:`, or `(tpm)`.
fn contains_ascii_alpha_token(lower: &str, token: &str) -> bool {
    let bytes = lower.as_bytes();
    let tlen = token.len();
    if tlen == 0 || bytes.len() < tlen {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(token) {
        let idx = start + rel;
        let end = idx + tlen;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphabetic();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Matches a numeric vendor error code (e.g. `"1302"`, `"1305"`, `"1311"`) at non-digit
/// boundaries when quoted (`"1302"`) or closely preceded by `code`/`err`/`status`/`errno`.
fn contains_vendor_error_code(lower: &str, code: &str) -> bool {
    let bytes = lower.as_bytes();
    let clen = code.len();
    if clen == 0 || bytes.len() < clen {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(code) {
        let idx = start + rel;
        let end = idx + clen;
        let left_non_digit = idx == 0 || !bytes[idx - 1].is_ascii_digit();
        let right_non_digit = end == bytes.len() || !bytes[end].is_ascii_digit();
        if left_non_digit && right_non_digit {
            let quoted = idx > 0
                && end < bytes.len()
                && ((bytes[idx - 1] == b'"' && bytes[end] == b'"')
                    || (bytes[idx - 1] == b'\'' && bytes[end] == b'\''));
            if quoted {
                return true;
            }
            let mut prefix_start = idx.saturating_sub(24);
            while prefix_start < idx && !lower.is_char_boundary(prefix_start) {
                prefix_start += 1;
            }
            let prefix = &lower[prefix_start..idx];
            if prefix.contains("code")
                || prefix.contains("err")
                || prefix.contains("status")
                || prefix.contains("errno")
            {
                return true;
            }
        }
        start = idx + 1;
    }
    false
}

/// Returns `true` when an error body contains explicit minute-level, QPS/RPM/TPM, or vendor
/// rate-limit signals (`rate limit`, `rpm`, `tpm`, `qps`, `per minute`, `速率限制`, `每分钟`,
/// `分钟级`, vendor codes `1302` / `1305` / `1311`). These always classify as `[transient:429]`
/// even if the HTTP status is 400/403 or the body also mentions `"quota"`.
pub(crate) fn looks_like_explicit_rate_limit(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("ratelimit")
        || contains_ascii_alpha_token(&lower, "rpm")
        || contains_ascii_alpha_token(&lower, "tpm")
        || contains_ascii_alpha_token(&lower, "qps")
        || lower.contains("per minute")
        || lower.contains("per-minute")
        || lower.contains("per_minute")
        || body.contains("速率限制")
        || body.contains("每分钟")
        || body.contains("分钟级")
        || contains_vendor_error_code(&lower, "1302")
        || contains_vendor_error_code(&lower, "1305")
        || contains_vendor_error_code(&lower, "1311")
}

/// Returns `true` when an error body indicates hard billing/balance exhaustion rather than
/// a transient minute-level/QPS rate limit.
pub(crate) fn looks_like_billing_exhaustion(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("insufficient_quota")
        || lower.contains("insufficient balance")
        || lower.contains("insufficient_balance")
        || lower.contains("credit balance is too low")
        || lower.contains("billing_error")
        || lower.contains("billing error")
        || lower.contains("arrearage")
        || body.contains("欠费")
        || body.contains("余额")
}

/// Classifies an HTTP status code + error body into a tagged [`CoreError::Model`] following
/// strict precedence: content policy -> explicit rate-limit -> billing/balance exhaustion
/// (`[tier:402]`) -> status-code defaults.
pub fn classify_http_error(code: u16, err_text: &str) -> CoreError {
    if looks_like_policy_rejection(code, err_text) {
        return CoreError::Model(format!(
            "{POLICY_ERROR_TAG} content rejected ({code}): {err_text}"
        ));
    }
    let lower = err_text.to_ascii_lowercase();
    if looks_like_explicit_rate_limit(err_text)
        || (code != 429 && lower.contains("too many requests"))
    {
        return CoreError::Model(format!("[transient:429] rate limited: {err_text}"));
    }
    if matches!(code, 400 | 402 | 403 | 429) && looks_like_billing_exhaustion(err_text) {
        return CoreError::Model(format!(
            "[tier:402] tier balance/quota exhausted: {err_text}"
        ));
    }
    match code {
        429 => CoreError::Model(format!("[transient:429] rate limited: {err_text}")),
        408 => CoreError::Model(format!(
            "[transient:timeout] request timeout (408): {err_text}"
        )),
        401..=403 => CoreError::Model(format!(
            "[tier:{code}] tier auth/quota rejected: {err_text}"
        )),
        400 if looks_like_thinking_param_rejection(err_text) => CoreError::Model(format!(
            "[tier:thinking_400] thinking parameter incompatible: {err_text}"
        )),
        500..=599 => CoreError::Model(format!(
            "[transient:{code}] upstream server error: {err_text}"
        )),
        400..=499 => CoreError::Model(format!("[permanent:{code}] client error: {err_text}")),
        _ => CoreError::Model(format!("http status {code}: {err_text}")),
    }
}

/// Classifies and converts a `genai::Error` into `CoreError::Model` without leaking
/// any `genai` types across the `qioqio-llm` crate boundary.
pub(crate) fn map_genai_error(err: genai::Error) -> CoreError {
    let retry_after_ms = extract_retry_after_ms(&err);
    if let Some(code) = extract_http_status_code(&err) {
        let err_text = err.to_string();
        return attach_retry_after_hint(classify_http_error(code, &err_text), retry_after_ms);
    }

    match &err {
        genai::Error::ChatResponse { body, .. } => {
            let body_text = body.to_string();
            let err_text = err.to_string();
            if looks_like_policy_rejection(400, &body_text) {
                CoreError::Model(format!("{POLICY_ERROR_TAG} content rejected: {err_text}"))
            } else if looks_like_explicit_rate_limit(&body_text)
                || body_text.to_ascii_lowercase().contains("too many requests")
            {
                attach_retry_after_hint(
                    CoreError::Model(format!("[transient:429] rate limited: {err_text}")),
                    retry_after_ms,
                )
            } else if looks_like_billing_exhaustion(&body_text) {
                CoreError::Model(format!(
                    "[tier:402] tier balance/quota exhausted: {err_text}"
                ))
            } else {
                let lower = body_text.to_ascii_lowercase();
                if lower.contains("overloaded") {
                    attach_retry_after_hint(
                        CoreError::Model(format!("[transient:529] upstream overloaded: {err_text}")),
                        retry_after_ms,
                    )
                } else if lower.contains("api_error")
                    || lower.contains("internal_server_error")
                    || lower.contains("server_error")
                    || lower.contains("service_unavailable")
                    || lower.contains("temporarily unavailable")
                {
                    attach_retry_after_hint(
                        CoreError::Model(format!(
                            "[transient:503] upstream server error: {err_text}"
                        )),
                        retry_after_ms,
                    )
                } else {
                    CoreError::Model(err_text)
                }
            }
        }
        genai::Error::WebModelCall { webc_error, .. }
        | genai::Error::WebAdapterCall { webc_error, .. } => {
            let msg = webc_error.to_string();
            let lower = msg.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                CoreError::Model(format!("[transient:timeout] {err}"))
            } else {
                CoreError::Model(format!("[transient:network] {err}"))
            }
        }
        genai::Error::WebStream { cause, .. } => {
            let lower = cause.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                CoreError::Model(format!("[transient:timeout] {err}"))
            } else {
                CoreError::Model(format!("[transient:network] {err}"))
            }
        }
        genai::Error::NoChatResponse { .. } => {
            CoreError::Model(format!("[transient:empty] {err}"))
        }
        genai::Error::RequiresApiKey { .. }
        | genai::Error::NoAuthResolver { .. }
        | genai::Error::NoAuthData { .. }
        | genai::Error::ChatReqHasNoMessages { .. }
        | genai::Error::LastChatMessageIsNotUser { .. }
        | genai::Error::MessageRoleNotSupported { .. }
        | genai::Error::MessageContentTypeNotSupported { .. }
        | genai::Error::AdapterNotSupported { .. }
        | genai::Error::AdapterKindMismatch { .. }
        | genai::Error::Resolver { .. }
        | genai::Error::ModelMapperFailed { .. } => {
            CoreError::Model(format!("[permanent:client] {err}"))
        }
        _ => CoreError::Model(err.to_string()),
    }
}

/// Transport-neutral facts for the output-ceiling manager, read off the raw error before
/// it is flattened into a `CoreError`.
pub(crate) fn rejection_facts(err: &genai::Error) -> RejectionFacts {
    let (truncated_tool_calls, usage) = match err {
        // HTTP 200 whose body could not be turned into a response: the only way a tool
        // call cut off by the output ceiling shows up in non-streaming mode.
        genai::Error::ChatResponseGeneration { response_body, .. } => (
            truncated_tool_calls(response_body),
            usage_from_body(response_body),
        ),
        _ => (None, (0, 0)),
    };
    RejectionFacts {
        http_status: extract_http_status_code(err),
        text: err.to_string(),
        truncated_tool_calls,
        usage,
        estimated_input_tokens: None,
    }
}
