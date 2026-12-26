use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::HeaderMap;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Computes lowercase hex SHA-256 digest of raw bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

/// Computes lowercase hex SHA-256 digest of a UTF-8 token string.
#[must_use]
pub fn sha256_str(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// Encodes raw bytes as lowercase hex.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Constant-time equality comparison for byte slices of equal length.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Constant-time comparison of two hex strings (case-insensitive on ASCII hex).
#[must_use]
pub fn constant_time_hex_eq(a: &str, b: &str) -> bool {
    let la = a.trim().to_ascii_lowercase();
    let lb = b.trim().to_ascii_lowercase();
    constant_time_eq(la.as_bytes(), lb.as_bytes())
}

/// Generates a 256-bit cryptographically random URL-safe token with the given prefix
/// (e.g., `"qqw_"` for worker tokens, `"qqa_"` for admin tokens, `"qqt_"` for transfer tickets).
#[must_use]
pub fn generate_token(prefix: &str) -> String {
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let encoded = URL_SAFE_NO_PAD.encode(raw);
    format!("{prefix}{encoded}")
}

/// Returns a short non-secret prefix (up to 12 chars) for operator identification/revocation.
#[must_use]
pub fn token_prefix(token: &str) -> String {
    token.chars().take(12).collect()
}

/// Verifies a raw bearer/path/query token against a stored SHA-256 hex digest using
/// constant-time comparison.
#[must_use]
pub fn verify_token_hash(raw_token: &str, expected_sha256_hex: &str) -> bool {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() || expected_sha256_hex.is_empty() {
        return false;
    }
    let computed = sha256_str(trimmed);
    constant_time_eq(computed.as_bytes(), expected_sha256_hex.as_bytes())
}

/// Extracts `Bearer <token>` from an HTTP `Authorization` header.
#[must_use]
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("Bearer ") {
        let tok = rest.trim();
        if !tok.is_empty() {
            return Some(tok);
        }
    } else if let Some(rest) = trimmed.strip_prefix("bearer ") {
        let tok = rest.trim();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

/// Redacts `/w/<token>/...` path segments and `?t=<token>` query parameters before logging.
#[must_use]
pub fn redact_uri_tokens(raw_uri: &str) -> String {
    let (path_part, query_part) = match raw_uri.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_uri, None),
    };

    let redacted_path = if let Some(rest) = path_part.strip_prefix("/w/") {
        match rest.split_once('/') {
            Some((_, suffix)) => format!("/w/<redacted>/{suffix}"),
            None => "/w/<redacted>".to_owned(),
        }
    } else {
        path_part.to_owned()
    };

    match query_part {
        None => redacted_path,
        Some(q) => {
            let redacted_pairs: Vec<String> = q
                .split('&')
                .map(|pair| {
                    if let Some((k, _)) = pair.split_once('=')
                        && (k == "t" || k == "token")
                    {
                        format!("{k}=<redacted>")
                    } else {
                        pair.to_owned()
                    }
                })
                .collect();
            format!("{redacted_path}?{}", redacted_pairs.join("&"))
        }
    }
}
