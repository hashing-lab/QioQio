//! 开发模式的凭据掩码（只作用于记录里的头部与 query **值**）。
//!
//! - 判定为凭据的头（Authorization / API Key / Cookie / token / secret …）
//!   与 query 里的凭据参数，值替换为可辨认指纹：保留认证 scheme + 首尾
//!   各若干字符（`Bearer sk-a…9f2c`），足以区分「用的是哪把 key」而拿不到
//!   key 本身；
//! - settings `redact=false` 时调用方传 `redact=false`，值原样保留（记录
//!   只存在于 daemon 内存 ring，不落盘）；
//! - 转发链路绝不经过本模块：掩码只发生在「复制进记录」的那一份上。

use http::HeaderMap;

use qioqio_contract::HeaderPair;

/// 头名（小写）含任一标记即判为凭据头。
const SENSITIVE_HEADER_MARKERS: &[&str] = &[
    "authorization",
    "api-key",
    "apikey",
    "token",
    "secret",
    "cookie",
    "password",
    "credential",
];

/// query 参数名（小写，`-` 视同 `_`）等于标记或以 `_<标记>` 结尾即判为凭据参数。
const SENSITIVE_QUERY_MARKERS: &[&str] = &["key", "token", "secret", "password", "credential"];

/// 头名是否属于凭据头（大小写不敏感）。
#[must_use]
pub fn is_sensitive_header(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    SENSITIVE_HEADER_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// 把一个秘密值替换为指纹：`<scheme><首部>…<尾部>`。
///
/// - scheme：首个空格前的 ASCII 字母数字/`-` 串（`Bearer`/`Basic`…）；
/// - 首尾各保留 `min(4, len/5)` 个字符；长度 < 10 时只剩 `****`。
#[must_use]
pub fn mask_secret(value: &str) -> String {
    let (scheme, secret) = split_scheme(value);
    let len = secret.chars().count();
    let keep = if len < 10 { 0 } else { (len / 5).min(4) };
    if keep == 0 {
        return format!("{scheme}****");
    }
    let head: String = secret.chars().take(keep).collect();
    let tail: String = secret.chars().skip(len - keep).collect();
    format!("{scheme}{head}…{tail}")
}

/// 认证 scheme 前缀：首段非空、只含 ASCII 字母数字或 `-`，后跟空格与余量。
fn split_scheme(value: &str) -> (String, &str) {
    match value.split_once(' ') {
        Some((scheme, rest))
            if !scheme.is_empty()
                && !rest.is_empty()
                && scheme
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-') =>
        {
            (format!("{scheme} "), rest)
        }
        _ => (String::new(), value),
    }
}

/// 头部复制进记录（保序、保留重复头；非 UTF-8 值有损转换）。
///
/// `redact=true` 时凭据头的值替换为 [`mask_secret`] 指纹。
#[must_use]
pub fn capture_headers(headers: &HeaderMap, redact: bool) -> Vec<HeaderPair> {
    headers
        .iter()
        .map(|(name, value)| {
            let text = String::from_utf8_lossy(value.as_bytes()).into_owned();
            let value = if redact && is_sensitive_header(name.as_str()) {
                mask_secret(&text)
            } else {
                text
            };
            HeaderPair {
                name: name.as_str().to_string(),
                value,
            }
        })
        .collect()
}

/// query 复制进记录（不含 `?`）：`redact=true` 时凭据参数的值替换为指纹，
/// 其余原样（保留原始百分号编码，不重排）。
#[must_use]
pub fn mask_query(query: &str, redact: bool) -> String {
    if !redact {
        return query.to_string();
    }
    query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) if is_sensitive_query_key(key) => {
                format!("{key}={}", mask_secret(value))
            }
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn is_sensitive_query_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase().replace('-', "_");
    SENSITIVE_QUERY_MARKERS.iter().any(|marker| {
        lowered == *marker
            || lowered.ends_with(&format!("_{marker}"))
            || lowered == format!("api{marker}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                http::HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn sensitive_header_names_by_marker() {
        for name in [
            "authorization",
            "Authorization",
            "proxy-authorization",
            "x-api-key",
            "api-key",
            "x-goog-api-key",
            "cookie",
            "set-cookie",
            "x-agent-router-token",
            "x-auth-token",
            "client-secret",
        ] {
            assert!(is_sensitive_header(name), "{name} must be sensitive");
        }
        // 调试需要原样看到的常见头不被误掩。
        for name in [
            "host",
            "content-type",
            "anthropic-version",
            "anthropic-beta",
            "user-agent",
            "accept-encoding",
            "x-request-id",
            "openai-organization",
            "x-stainless-lang",
            "x-goog-api-client",
            "sec-websocket-key",
            "x-agent-router-app",
        ] {
            assert!(!is_sensitive_header(name), "{name} must stay visible");
        }
    }

    #[test]
    fn mask_keeps_scheme_and_fingerprint() {
        assert_eq!(
            mask_secret("Bearer sk-ant-api03-AbCdEfGh1234567890"),
            "Bearer sk-a…7890"
        );
        // 规则：首尾各保留 min(4, len/5) 个字符。
        assert_eq!(mask_secret("Basic dXNlcjpwYXNzd29yZA=="), "Basic dXNl…ZA==");
        // 无 scheme：原样当秘密处理。
        assert_eq!(mask_secret("0123456789abcdefghij"), "0123…ghij");
        assert_eq!(mask_secret("0123456789abcdef"), "012…def");
        // 短值不泄露字符；空值恒 ****。
        assert_eq!(mask_secret("short"), "****");
        assert_eq!(mask_secret(""), "****");
        // 空 scheme、非法 scheme（含 `=`/`;`，如 cookie 值）都整体当秘密。
        assert_eq!(mask_secret("Bearer "), "****");
        assert_eq!(mask_secret("a=1; b=22"), "****");
    }

    #[test]
    fn mask_output_never_contains_the_whole_secret() {
        let secret = "sk-ant-api03-AbCdEfGh1234567890ZYXW";
        let masked = mask_secret(&format!("Bearer {secret}"));
        assert!(!masked.contains(&secret[4..secret.len() - 4]), "{masked}");
        assert!(masked.starts_with("Bearer sk-a…"), "{masked}");
    }

    #[test]
    fn capture_headers_masks_only_sensitive_values() {
        let map = headers(&[
            ("host", "api.anthropic.com"),
            ("authorization", "Bearer sk-ant-api03-AbCdEfGh1234567890"),
            ("anthropic-beta", "prompt-caching-2024-07-31"),
            ("set-cookie", "sid=abcdefgh12345678; Path=/"),
        ]);
        let pairs = capture_headers(&map, true);
        assert_eq!(pairs[0].name, "host");
        assert_eq!(pairs[0].value, "api.anthropic.com");
        assert_eq!(pairs[1].value, "Bearer sk-a…7890");
        assert_eq!(pairs[2].value, "prompt-caching-2024-07-31");
        assert!(
            !pairs[3].value.contains("abcdefgh12345678"),
            "{:?}",
            pairs[3]
        );
        // redact=false：原值保留。
        let raw = capture_headers(&map, false);
        assert_eq!(raw[1].value, "Bearer sk-ant-api03-AbCdEfGh1234567890");
        assert_eq!(raw[3].value, "sid=abcdefgh12345678; Path=/");
    }

    #[test]
    fn capture_headers_keeps_duplicates_in_order() {
        let map = headers(&[
            ("accept", "text/plain"),
            ("accept", "application/json"),
            ("x-request-id", "req_1"),
        ]);
        let pairs = capture_headers(&map, true);
        let names: Vec<&str> = pairs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["accept", "accept", "x-request-id"]);
        assert_eq!(pairs[1].value, "application/json");
    }

    #[test]
    fn mask_query_targets_credential_params_only() {
        assert_eq!(
            mask_query("beta=1&api_key=AIzaSyA1b2C3d4E5f6G7h8I9j0&alt=json", true),
            "beta=1&api_key=AIza…I9j0&alt=json"
        );
        assert_eq!(
            mask_query("key=abcdefgh12345678&token=tok_1234567890abc", true),
            "key=abc…678&token=tok…abc"
        );
        assert_eq!(
            mask_query("x-goog-api-key=abcdefgh12345678", true),
            "x-goog-api-key=abc…678"
        );
        // 无凭据参数原样；空值/无值段不乱。
        assert_eq!(
            mask_query("limit=10&stream=true", true),
            "limit=10&stream=true"
        );
        assert_eq!(mask_query("key=&flag", true), "key=****&flag");
        // redact=false 原样。
        assert_eq!(
            mask_query("api_key=abcdefgh12345678", false),
            "api_key=abcdefgh12345678"
        );
    }
}
