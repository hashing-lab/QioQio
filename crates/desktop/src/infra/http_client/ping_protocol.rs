//! Provider ping request and response adapters.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Structured result of a real quota-consuming `ping`/`pong` provider connectivity test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPingResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub status_code: Option<u16>,
    pub model: String,
    pub reply_preview: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub endpoint: String,
    pub error: Option<String>,
}

impl ProviderPingResult {
    /// Formats a concise bilingual feedback line showing latency, HTTP status, model, reply, and token usage.
    pub fn format_feedback(&self, locale: crate::i18n::Locale) -> Result<String, String> {
        let is_zh = locale == crate::i18n::Locale::ZhCn;
        if self.ok {
            let mut parts = vec![
                if is_zh {
                    format!("Ping 成功 · {} ms", self.latency_ms)
                } else {
                    format!("Ping OK · {} ms", self.latency_ms)
                },
            ];
            if let Some(code) = self.status_code {
                parts.push(format!("HTTP {code}"));
            }
            if !self.model.trim().is_empty() {
                parts.push(self.model.trim().to_owned());
            }
            if let Some(ref reply) = self.reply_preview
                && !reply.trim().is_empty()
            {
                parts.push(if is_zh {
                    format!("回复: {}", reply.trim())
                } else {
                    format!("reply: {}", reply.trim())
                });
            }
            if let (Some(i), Some(o)) = (self.input_tokens, self.output_tokens) {
                parts.push(format!("tokens {i}→{o}"));
            }
            Ok(parts.join(" · "))
        } else {
            let mut parts = vec![if is_zh {
                if self.latency_ms > 0 {
                    format!("Ping 失败 · {} ms", self.latency_ms)
                } else {
                    "Ping 失败".to_owned()
                }
            } else if self.latency_ms > 0 {
                format!("Ping failed · {} ms", self.latency_ms)
            } else {
                "Ping failed".to_owned()
            }];
            if let Some(code) = self.status_code {
                parts.push(format!("HTTP {code}"));
            }
            if let Some(ref err) = self.error
                && !err.trim().is_empty()
            {
                parts.push(err.trim().to_owned());
            }
            Err(parts.join(" · "))
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PingRequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

pub(super) fn has_versioned_tail(base: &str) -> bool {
    let seg = base.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut chars = seg.chars();
    matches!(chars.next(), Some('v' | 'V')) && chars.next().is_some_and(|c| c.is_ascii_digit())
}

pub(super) fn scrub_ping_secret(raw: &str, secret: Option<&str>) -> String {
    let mut cleaned = raw.to_owned();
    if let Some(s) = secret.map(str::trim).filter(|s| s.len() >= 4) {
        cleaned = cleaned.replace(s, "[REDACTED]");
    }
    cleaned
}

/// Builds the protocol-specific real inference `ping`/`pong` HTTP request specification.
#[must_use]
pub fn build_ping_request_spec(
    base_url: &str,
    protocol: &str,
    secret: Option<&str>,
    model: &str,
) -> PingRequestSpec {
    let base = base_url.trim().trim_end_matches('/');
    let proto = protocol.trim().to_ascii_lowercase();
    let mut headers = Vec::new();
    match proto.as_str() {
        "anthropic" => {
            let url = if base.ends_with("/messages") {
                base.to_owned()
            } else if has_versioned_tail(base) {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            if let Some(k) = secret {
                headers.push(("x-api-key".to_owned(), k.to_owned()));
            }
            headers.push(("anthropic-version".to_owned(), "2023-06-01".to_owned()));
            let body = serde_json::json!({
                "model": model,
                "max_tokens": 16,
                "system": "Reply with exactly: pong",
                "messages": [{ "role": "user", "content": "ping" }]
            });
            PingRequestSpec { url, headers, body }
        }
        "gemini" if !base.ends_with("/openai") => {
            let url = if base.ends_with(":generateContent") {
                base.to_owned()
            } else if base.ends_with("/models") {
                format!("{base}/{model}:generateContent")
            } else if has_versioned_tail(base) {
                format!("{base}/models/{model}:generateContent")
            } else {
                format!("{base}/v1beta/models/{model}:generateContent")
            };
            if let Some(k) = secret {
                headers.push(("x-goog-api-key".to_owned(), k.to_owned()));
            }
            let body = serde_json::json!({
                "contents": [{ "role": "user", "parts": [{ "text": "Reply with exactly: pong" }] }],
                "generationConfig": { "maxOutputTokens": 16, "temperature": 0 }
            });
            PingRequestSpec { url, headers, body }
        }
        _ => {
            let url = if base.ends_with("/chat/completions") {
                base.to_owned()
            } else if has_versioned_tail(base) || base.ends_with("/openai") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            if let Some(k) = secret {
                headers.push(("authorization".to_owned(), format!("Bearer {k}")));
            }
            let body = serde_json::json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": "Reply with exactly: pong" },
                    { "role": "user", "content": "ping" }
                ],
                "max_tokens": 16,
                "temperature": 0,
                "stream": false
            });
            PingRequestSpec { url, headers, body }
        }
    }
}

/// Parses an upstream inference HTTP response from a `ping`/`pong` probe into `ProviderPingResult`.
#[must_use]
pub fn parse_ping_response(
    protocol: &str,
    endpoint: &str,
    requested_model: &str,
    status: u16,
    latency_ms: u64,
    body_bytes: &[u8],
    secret: Option<&str>,
) -> ProviderPingResult {
    let proto = protocol.trim().to_ascii_lowercase();
    if !(200..300).contains(&status) {
        let raw_err = if let Ok(val) = serde_json::from_slice::<Value>(body_bytes) {
            val.get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .or_else(|| val.get("message").and_then(|m| m.as_str()))
                .or_else(|| val.get("msg").and_then(|m| m.as_str()))
                .map(str::to_owned)
                .unwrap_or_else(|| String::from_utf8_lossy(body_bytes).into_owned())
        } else {
            String::from_utf8_lossy(body_bytes).into_owned()
        };
        let clean = scrub_ping_secret(&raw_err, secret)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let truncated = if clean.chars().count() > 160 {
            format!("{}…", clean.chars().take(160).collect::<String>())
        } else {
            clean
        };
        return ProviderPingResult {
            ok: false,
            latency_ms,
            status_code: Some(status),
            model: requested_model.to_owned(),
            reply_preview: None,
            input_tokens: None,
            output_tokens: None,
            endpoint: endpoint.to_owned(),
            error: Some(if truncated.is_empty() {
                format!("upstream returned HTTP {status}")
            } else {
                truncated
            }),
        };
    }

    let parsed = serde_json::from_slice::<Value>(body_bytes).ok();
    let resp_model = parsed
        .as_ref()
        .and_then(|v| v.get("model").or_else(|| v.get("modelVersion")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| requested_model.to_owned());

    let reply_preview = parsed
        .as_ref()
        .and_then(|val| match proto.as_str() {
            "anthropic" => val.get("content").and_then(|c| c.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            "gemini" => val
                .get("candidates")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|cand| cand.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .or_else(|| {
                    val.get("choices")
                        .and_then(|c| c.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("message"))
                        .and_then(|m| m.get("content").and_then(|v| v.as_str()))
                        .map(str::to_owned)
                }),
            _ => val
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| {
                    m.get("content")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| m.get("reasoning_content").and_then(|v| v.as_str()))
                })
                .map(str::to_owned),
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.chars().count() > 48 {
                format!("{}…", s.chars().take(48).collect::<String>())
            } else {
                s
            }
        });

    let (input_tokens, output_tokens) = parsed.as_ref().map_or((None, None), |val| {
        if let Some(u) = val.get("usage") {
            (
                u.get("input_tokens")
                    .or_else(|| u.get("prompt_tokens"))
                    .and_then(Value::as_u64),
                u.get("output_tokens")
                    .or_else(|| u.get("completion_tokens"))
                    .and_then(Value::as_u64),
            )
        } else if let Some(u) = val.get("usageMetadata") {
            (
                u.get("promptTokenCount").and_then(Value::as_u64),
                u.get("candidatesTokenCount").and_then(Value::as_u64),
            )
        } else {
            (None, None)
        }
    });

    ProviderPingResult {
        ok: true,
        latency_ms,
        status_code: Some(status),
        model: resp_model,
        reply_preview,
        input_tokens,
        output_tokens,
        endpoint: endpoint.to_owned(),
        error: None,
    }
}
